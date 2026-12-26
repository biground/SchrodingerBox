//! Comprehensive unit test suite for WO-209 (`features/cards/**`).
//!
//! Covers:
//! - Exact [`CardTargetContext`] routing (approving A while viewing B, cross-host identical
//!   `thread_id` isolation, zero `active_thread_id` usage)
//! - Anti-double-submit protection (in-flight accepted card never re-dispatches; settles on receipt;
//!   recovers to retryable state on `CoreEvent::Error` or immediate disconnect/backpressure)
//! - Session-scoped approval rules (`approval_target_supports_session_allow` & marker encoding)
//! - Single-question and multi-question `QuestionSubmission` assembly & cancellation
//! - Execution plan card summary, segmented progress bar & rendering
//! - True Myers O(ND) multi-hunk Diff correctness & large-Diff `plan_diff_render_lines` folding
//! - Adjacent tool-call group aggregation & `TurnProcessSummary`
//! - Complete 7-pool (159-line) humorous process copy determinism & disabled fallback
//! - Global `cx.store.toast` reuse (zero secondary Toast overlay)
//! - Static source guards (`>= 15px` UI font floor, `>= 13px` code font floor, zero `sh_floating`,
//!   zero `on_key_down`, zero `active_thread_id`, every `svg(` explicitly `.text_color(` tinted).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use nsh_core::element::reactive::Runtime;
use workbench_core::command::CoreEvent;
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    AgyPlanEntry, AgyPlanSnapshot, AgyPlanStepStatus, ApprovalDetail, ApprovalTargetKind,
    DiffLineKind, HarnessKind, InteractionCard, InteractionPayload, InteractionResolution,
    QuestionDetail, QuestionOption, QuestionPromptAnswer, QuestionPromptItem,
    SESSION_APPROVAL_NOTE_MARKER, ThreadRunState, ThreadSummary, ToolCallRecord, ToolPayload,
    ToolStatus, TranscriptItem, TurnMetrics, UnifiedDiffFile, WorkbenchStore,
};
use workbench_core::theme::{ThemeMode, ToolCategory};

use crate::bridge::{apply_ui_effect_immediate, reduce};
use crate::contracts::{CardTargetContext, FeatureCtx, UiIntent, WindowScope};
use crate::features::build_feature_ports;
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{FontConfig, NshTheme, ToastTone, UiPreferences};
use crate::window::Backdrop;

use super::*;

fn deliver_core_event(ui: &UiStore, event: CoreEvent) {
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce(ui, event, &mut dirty, &mut effects);
    ui.commit_dirty(&dirty);
    for eff in effects {
        apply_ui_effect_immediate(ui, eff);
    }
}

struct LocalPrefsTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: crate::theme::UiPreferences,
}

impl LocalPrefsTestGuard {
    fn acquire() -> Self {
        let lock = crate::theme::preferences::test_preferences_lock();
        let saved = crate::theme::current_ui_preferences();
        crate::theme::preferences::reset_test_ui_preferences(crate::theme::UiPreferences::default());
        Self { _lock: lock, saved }
    }
}

impl Drop for LocalPrefsTestGuard {
    fn drop(&mut self) {
        crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
    }
}

fn make_test_theme(mode: ThemeMode) -> NshTheme {
    NshTheme::with_preferences_and_backdrop(
        mode,
        FontConfig::platform_default(),
        &UiPreferences::default(),
        false,
        Backdrop::Opaque,
    )
}

fn make_thread(id: &str, harness: HarnessKind) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: "ws-1".to_owned(),
        title: format!("会话 {id}"),
        harness,
        native_session_id: None,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        transcript: Vec::new(),
        archived_history_pages: Vec::new(),
        total_transcript_items: 0,
        earliest_loaded_seq: None,
        latest_loaded_seq: None,
        has_older_history: false,
        has_newer_history: false,
        transcript_loaded: true,
        turn_changes: Vec::new(),
        has_unread_changes: false,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        permission_mode: None,
    }
}

fn make_test_ctx(model: WorkbenchStore) -> (FeatureCtx, Rc<RefCell<Vec<UiIntent>>>) {
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        None,
        false,
        false,
    ));
    let recorded: Rc<RefCell<Vec<UiIntent>>> = Rc::new(RefCell::new(Vec::new()));
    let recorded_emit = Rc::clone(&recorded);
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        store.preflight_review.borrow().clone(),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let cx = FeatureCtx {
        store,
        emit: Rc::new(move |intent| recorded_emit.borrow_mut().push(intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);
    (cx, recorded)
}

fn sample_approval_card(id: &str, resolution: Option<InteractionResolution>) -> InteractionCard {
    InteractionCard {
        id: id.to_owned(),
        related_tool_id: None,
        title: "执行命令审批".to_owned(),
        summary: "运行测试".to_owned(),
        payload: InteractionPayload::Approval(ApprovalDetail {
            target: ApprovalTargetKind::Command,
            reason: Some("执行单元测试".to_owned()),
            command: Some("cargo test".to_owned()),
            cwd: Some("/workspace/app".to_owned()),
            diff_files: Vec::new(),
        }),
        resolution,
    }
}

fn sample_tool(
    id: &str,
    category: ToolCategory,
    tool_name: &str,
    summary: &str,
    status: ToolStatus,
    duration_ms: Option<u64>,
) -> ToolCallRecord {
    ToolCallRecord {
        id: id.to_owned(),
        category,
        tool_name: tool_name.to_owned(),
        summary: summary.to_owned(),
        status,
        line_count: None,
        duration_ms,
        payload: ToolPayload::Text {
            detail: String::new(),
        },
        expanded: false,
    }
}

#[test]
fn approval_while_viewing_thread_b_dispatches_strictly_to_card_target_a() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thread-A", HarnessKind::Codex));
    model
        .threads
        .push(make_thread("thread-B", HarnessKind::Agy));
    // User is actively viewing thread-B while approving card belonging to thread-A!
    model.active_thread_id = Some("thread-B".to_owned());

    let (cx, intents) = make_test_ctx(model);
    let target_a = CardTargetContext::local("thread-A");
    let card_a = sample_approval_card("ia-A-1", None);

    let domain = card_domain_store(&cx.store);
    domain.set_approval_note(
        InteractionSubmissionKey::from_target(&target_a, &card_a.id),
        "已确认风险可控".to_owned(),
    );

    assert_eq!(
        try_submit_approval(&cx, &target_a, &card_a, true, false),
        SubmitAttempt::Dispatched
    );

    let list = intents.borrow();
    assert_eq!(list.len(), 1);
    match &list[0] {
        UiIntent::ResolveApproval(decision) => {
            assert_eq!(decision.host_id, None);
            assert_eq!(decision.shared_workspace_id, None);
            assert_eq!(decision.thread_id, "thread-A");
            assert_eq!(decision.interaction_id, "ia-A-1");
            assert!(decision.approved);
            assert!(!decision.for_session);
            assert_eq!(decision.note.as_deref(), Some("已确认风险可控"));
        }
        other => panic!("expected ResolveApproval, got {other:?}"),
    }
}

#[test]
fn cross_host_identical_thread_id_isolation_and_error_recovery() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, intents) = make_test_ctx(model);

    let target_h1 = CardTargetContext::remote("host-1", Some("sw-alpha".to_owned()), "same-tid");
    let target_h2 = CardTargetContext::remote("host-2", Some("sw-beta".to_owned()), "same-tid");
    let card = sample_approval_card("ia-shared", None);

    // Submit on host-1 -> accepted & in-flight
    assert_eq!(
        try_submit_approval(&cx, &target_h1, &card, true, false),
        SubmitAttempt::Dispatched
    );
    // Second click on host-1 MUST NOT re-send while awaiting receipt!
    assert_eq!(
        try_submit_approval(&cx, &target_h1, &card, true, false),
        SubmitAttempt::AlreadyInFlight
    );
    // Clicking host-2 with the EXACT SAME thread_id + interaction_id MUST succeed independently!
    assert_eq!(
        try_submit_approval(&cx, &target_h2, &card, false, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(intents.borrow().len(), 2);

    match (&intents.borrow()[0], &intents.borrow()[1]) {
        (UiIntent::ResolveApproval(d1), UiIntent::ResolveApproval(d2)) => {
            assert_eq!(d1.host_id.as_deref(), Some("host-1"));
            assert_eq!(d1.shared_workspace_id.as_deref(), Some("sw-alpha"));
            assert_eq!(d1.thread_id, "same-tid");
            assert!(d1.approved);

            assert_eq!(d2.host_id.as_deref(), Some("host-2"));
            assert_eq!(d2.shared_workspace_id.as_deref(), Some("sw-beta"));
            assert_eq!(d2.thread_id, "same-tid");
            assert!(!d2.approved);
        }
        other => panic!("unexpected intents: {other:?}"),
    }

    // Error scoped to host-1/same-tid unlocks ONLY host-1 for retry and leaves host-2 in-flight!
    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveRemoteInteraction(host-1/same-tid)".to_owned(),
            message: "peer rpc timeout".to_owned(),
        },
    );

    let domain = card_domain_store(&cx.store);
    let key_h1 = InteractionSubmissionKey::from_target(&target_h1, &card.id);
    let key_h2 = InteractionSubmissionKey::from_target(&target_h2, &card.id);
    assert_eq!(
        domain.submission_status(&key_h1),
        SubmissionStatus::Failed("peer rpc timeout".to_owned())
    );
    assert_eq!(
        domain.submission_status(&key_h2),
        SubmissionStatus::Submitting
    );

    // Global Toast must have been updated via cx.store.toast (reused, not separate overlay)
    assert!(cx.store.toast.borrow().is_visible());
    assert_eq!(
        cx.store.toast.borrow().current().map(|t| t.tone),
        Some(ToastTone::Error)
    );

    // host-1 can now retry explicitly; host-2 still blocks duplicate click!
    assert_eq!(
        try_submit_approval(&cx, &target_h2, &card, false, false),
        SubmitAttempt::AlreadyInFlight
    );
    assert_eq!(
        try_submit_approval(&cx, &target_h1, &card, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(intents.borrow().len(), 3);

    // Receipt for host-2 settles host-2 permanently; host-1 stays Submitting.
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::RemoteInteractionResolved {
            host_id: "host-2".to_owned(),
            thread_id: "same-tid".to_owned(),
            interaction_id: "ia-shared".to_owned(),
            resolved: true,
            already_resolved: false,
            resolution: Some(InteractionResolution::Rejected { note: None }),
            state: ThreadRunState::Idle,
            pending_interactions: Vec::new(),
        },
    );
    assert_eq!(domain.submission_status(&key_h2), SubmissionStatus::Settled);
    assert_eq!(
        domain.submission_status(&key_h1),
        SubmissionStatus::Submitting
    );
    assert_eq!(
        try_submit_approval(&cx, &target_h2, &card, false, false),
        SubmitAttempt::AlreadyInFlight
    );
}

#[test]
fn resolved_card_cannot_be_resubmitted_and_local_disconnect_unlocks_retry() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, intents) = make_test_ctx(model);
    let target = CardTargetContext::local("thr-local");

    let resolved_card = sample_approval_card(
        "ia-done",
        Some(InteractionResolution::Approved { note: None }),
    );
    assert_eq!(
        try_submit_approval(&cx, &target, &resolved_card, true, false),
        SubmitAttempt::AlreadyResolved
    );
    assert!(intents.borrow().is_empty());

    // Simulate immediate disconnect during dispatch -> unlocks for retry with Toast.
    let pending_card = sample_approval_card("ia-dc", None);
    let store_ref = Rc::clone(&cx.store);
    let cx_dc = FeatureCtx {
        store: Rc::clone(&cx.store),
        emit: Rc::new(move |_| {
            *store_ref.transport_disconnected.borrow_mut() = true;
        }),
        ports: Rc::clone(&cx.ports),
        window_scope: WindowScope::Workbench,
    };
    assert_eq!(
        try_submit_approval(&cx_dc, &target, &pending_card, true, false),
        SubmitAttempt::FailedImmediate
    );
    let domain = card_domain_store(&cx.store);
    let key = InteractionSubmissionKey::from_target(&target, &pending_card.id);
    assert!(matches!(
        domain.submission_status(&key),
        SubmissionStatus::Failed(_)
    ));

    // Recover transport -> retry succeeds.
    *cx.store.transport_disconnected.borrow_mut() = false;
    assert_eq!(
        try_submit_approval(&cx, &target, &pending_card, true, false),
        SubmitAttempt::Dispatched
    );
}

#[test]
fn session_allow_rules_match_codex_only_and_marker_encoding() {
    assert!(approval_target_supports_session_allow(
        HarnessKind::Codex,
        ApprovalTargetKind::Command
    ));
    assert!(approval_target_supports_session_allow(
        HarnessKind::Codex,
        ApprovalTargetKind::FileChange
    ));
    assert!(approval_target_supports_session_allow(
        HarnessKind::Codex,
        ApprovalTargetKind::Elicitation
    ));
    assert!(approval_target_supports_session_allow(
        HarnessKind::Codex,
        ApprovalTargetKind::Permissions
    ));
    assert!(!approval_target_supports_session_allow(
        HarnessKind::Codex,
        ApprovalTargetKind::Confirm
    ));

    for non_codex in [HarnessKind::Agy, HarnessKind::Pi] {
        for target in [
            ApprovalTargetKind::Command,
            ApprovalTargetKind::FileChange,
            ApprovalTargetKind::Elicitation,
            ApprovalTargetKind::Permissions,
            ApprovalTargetKind::Confirm,
        ] {
            assert!(!approval_target_supports_session_allow(non_codex, target));
        }
    }

    let encoded = session_approval_submission_note();
    assert_eq!(encoded, SESSION_APPROVAL_NOTE_MARKER);
    let res = InteractionResolution::Approved {
        note: Some(encoded),
    };
    assert!(res.is_approved_for_session());
    assert_eq!(res.badge(), "本会话已批准");
    assert_eq!(res.display_note(), None);

    // Local session-allow sets for_session=true; remote session-allow encodes marker into note.
    let local_decision = build_approval_decision(
        &CardTargetContext::local("t-local"),
        "ia-1",
        true,
        true,
        Some("放行本会话"),
    );
    assert!(local_decision.for_session);
    assert_eq!(local_decision.note.as_deref(), Some("放行本会话"));

    let remote_decision = build_approval_decision(
        &CardTargetContext::remote("h-1", Some("sw-1".to_owned()), "t-remote"),
        "ia-2",
        true,
        true,
        Some("允许测试"),
    );
    assert!(remote_decision.for_session);
    assert_eq!(
        remote_decision.note.as_deref(),
        Some("__workbench_approve_for_session__:允许测试")
    );
}

#[test]
fn multi_question_submission_assembly_cancellation_and_dedup() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, intents) = make_test_ctx(model);
    let target = CardTargetContext::local("thr-q");

    let detail = QuestionDetail {
        prompt: String::new(),
        multi_select: false,
        options: Vec::new(),
        allow_free_text: false,
        multiline: false,
        free_text_placeholder: None,
        draft_selected: Vec::new(),
        draft_free_text: String::new(),
        prompts: vec![
            QuestionPromptItem {
                id: "p1".to_owned(),
                header: "部署目标".to_owned(),
                question: "选择目标环境".to_owned(),
                is_multi_select: false,
                options: vec![
                    QuestionOption {
                        id: "staging".to_owned(),
                        label: "Staging".to_owned(),
                        description: None,
                    },
                    QuestionOption {
                        id: "prod".to_owned(),
                        label: "Prod".to_owned(),
                        description: None,
                    },
                ],
                allow_free_text: false,
                multiline: false,
                free_text_placeholder: None,
                selected_option_ids: Vec::new(),
                draft_free_text: String::new(),
            },
            QuestionPromptItem {
                id: "p2".to_owned(),
                header: "附加选项".to_owned(),
                question: "选择需要开启的检查".to_owned(),
                is_multi_select: true,
                options: vec![
                    QuestionOption {
                        id: "lint".to_owned(),
                        label: "Lint".to_owned(),
                        description: None,
                    },
                    QuestionOption {
                        id: "test".to_owned(),
                        label: "Test".to_owned(),
                        description: None,
                    },
                ],
                allow_free_text: true,
                multiline: false,
                free_text_placeholder: Some("补充说明".to_owned()),
                selected_option_ids: Vec::new(),
                draft_free_text: String::new(),
            },
        ],
    };

    let card = InteractionCard {
        id: "ia-multi-q".to_owned(),
        related_tool_id: None,
        title: "发布配置确认".to_owned(),
        summary: "请回答 2 个问题".to_owned(),
        payload: InteractionPayload::Question(detail.clone()),
        resolution: None,
    };

    // Incomplete draft cannot submit.
    assert_eq!(
        try_submit_question(&cx, &target, &card, false),
        SubmitAttempt::InvalidPayload
    );
    assert!(intents.borrow().is_empty());

    let domain = card_domain_store(&cx.store);
    let key = InteractionSubmissionKey::from_target(&target, &card.id);
    assert!(domain.toggle_question_option(key.clone(), &detail, Some(0), "staging"));
    assert!(domain.toggle_question_option(key.clone(), &detail, Some(1), "lint"));
    assert!(domain.toggle_question_option(key.clone(), &detail, Some(1), "test"));
    assert!(domain.set_question_free_text(
        key.clone(),
        &detail,
        Some(1),
        "  跳过慢速基准  ".to_owned(),
    ));

    assert_eq!(
        try_submit_question(&cx, &target, &card, false),
        SubmitAttempt::Dispatched
    );
    // Anti-double-submit blocks immediate second click.
    assert_eq!(
        try_submit_question(&cx, &target, &card, false),
        SubmitAttempt::AlreadyInFlight
    );

    let list = intents.borrow();
    assert_eq!(list.len(), 1);
    match &list[0] {
        UiIntent::SubmitQuestion(sub) => {
            assert_eq!(sub.thread_id, "thr-q");
            assert_eq!(sub.interaction_id, "ia-multi-q");
            assert!(!sub.cancelled);
            assert_eq!(
                sub.multi_answers,
                vec![
                    QuestionPromptAnswer {
                        prompt_id: "p1".to_owned(),
                        selected_options: vec!["staging".to_owned()],
                        free_text: None,
                    },
                    QuestionPromptAnswer {
                        prompt_id: "p2".to_owned(),
                        selected_options: vec!["lint".to_owned(), "test".to_owned()],
                        free_text: Some("跳过慢速基准".to_owned()),
                    },
                ]
            );
        }
        other => panic!("expected SubmitQuestion, got {other:?}"),
    }
    drop(list);

    // Separate card supports cancellation even with empty draft.
    let cancel_card = InteractionCard {
        id: "ia-cancel-q".to_owned(),
        ..card
    };
    assert_eq!(
        try_submit_question(&cx, &target, &cancel_card, true),
        SubmitAttempt::Dispatched
    );
    match intents.borrow().last() {
        Some(UiIntent::SubmitQuestion(sub)) => {
            assert_eq!(sub.interaction_id, "ia-cancel-q");
            assert!(sub.cancelled);
        }
        other => panic!("expected cancelled SubmitQuestion, got {other:?}"),
    }
}

#[test]
fn plan_card_summarizes_progress_segments_and_renders_cleanly() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let theme = make_test_theme(ThemeMode::Dark);

    let plan = AgyPlanSnapshot {
        entries: vec![
            AgyPlanEntry {
                content: "阅读冻结契约".to_owned(),
                status: AgyPlanStepStatus::Completed,
                priority: None,
            },
            AgyPlanEntry {
                content: "迁移交互卡片".to_owned(),
                status: AgyPlanStepStatus::InProgress,
                priority: None,
            },
            AgyPlanEntry {
                content: "补齐单元测试".to_owned(),
                status: AgyPlanStepStatus::Pending,
                priority: None,
            },
        ],
        turn_seq: Some(12),
        updated_at_ms: 1_700_000_000_000,
    };

    let summary = summarize_plan_snapshot(&plan);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.in_progress, 1);
    assert_eq!(summary.pending, 1);
    assert_eq!(summary.total, 3);
    assert!(!summary.all_done);
    assert_eq!(summary.counter_label, "1/3");
    assert_eq!(summary.summary_text, "进行中：迁移交互卡片");

    let segments = plan_progress_segment_colors(&theme, &plan);
    assert_eq!(segments.len(), 3);
    assert_eq!(segments[0], theme.signal_success);
    assert_eq!(segments[1], theme.signal_running);
    assert_eq!(segments[2], theme.line_strong);

    // Smoke-render both collapsed and expanded plan card views inside NSH runtime.
    let _collapsed = render_execution_plan_card(&theme, "plan-1", &plan, false, true, None);
    let _expanded = render_execution_plan_card(&theme, "plan-1", &plan, true, true, None);
}

#[test]
fn myers_multi_hunk_diff_accuracy_and_large_diff_line_folding() {
    let old_lines: Vec<String> = (1..=30).map(|i| format!("line-{i}")).collect();
    let mut new_lines = old_lines.clone();
    new_lines[2] = "line-3-edited".to_owned();
    new_lines.insert(3, "line-3b-added".to_owned());
    new_lines[26] = "line-26-edited".to_owned();

    let old_text = old_lines.join("\r\n");
    let new_text = new_lines.join("\n");

    let diff_file = compute_myers_unified_diff_file("src/demo.rs", &old_text, &new_text, true);
    assert_eq!(
        diff_file.hunks.len(),
        2,
        "distant edits must produce 2 separate hunks rather than a pseudo full-file diff"
    );
    assert_eq!(diff_file.additions, 3);
    assert_eq!(diff_file.deletions, 2);
    assert!(
        diff_file.hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.content == "line-3b-added")
    );
    assert!(
        diff_file.hunks[1]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Removed && l.content == "line-26")
    );

    // Identical content produces zero hunks.
    assert!(build_myers_unified_diff(&old_text, &old_lines.join("\n")).is_empty());

    // Large multi-hunk Diff folding protection (`plan_diff_render_lines`).
    let mut raw = String::from("@@ -1,250 +1,250 @@");
    for i in 1..=250 {
        raw.push_str(&format!("\n+hunk1-line-{i}"));
    }
    raw.push_str("\n@@ -500,250 +500,250 @@");
    for i in 1..=250 {
        raw.push_str(&format!("\n+hunk2-line-{i}"));
    }
    raw.push_str("\n@@ -900,50 +900,50 @@");
    for i in 1..=50 {
        raw.push_str(&format!("\n+hunk3-line-{i}"));
    }
    let large_file = UnifiedDiffFile::from_unified_diff("src/large.rs", &raw, true);

    let capped = plan_diff_render_lines(&large_file, Some(DEFAULT_DIFF_MAX_RENDER_LINES));
    assert_eq!(capped.total_lines, 550);
    assert_eq!(capped.shown_lines, 400);
    assert_eq!(capped.omitted_lines, 150);
    assert_eq!(capped.visible_hunks, vec![(0, 250), (1, 150)]);

    let full = plan_diff_render_lines(&large_file, None);
    assert_eq!(full.total_lines, 550);
    assert_eq!(full.shown_lines, 550);
    assert_eq!(full.omitted_lines, 0);
    assert_eq!(full.visible_hunks, vec![(0, 250), (1, 250), (2, 50)]);
}

#[test]
fn tool_group_and_turn_process_aggregation_and_humor_pools() {
    // 1. Complete 7-pool 159 unique non-empty humor copy check (1:1 GPUI baseline).
    let pools = [
        HUMOR_RUNNING,
        HUMOR_SUCCEEDED,
        HUMOR_PARTIAL,
        HUMOR_FAILED,
        HUMOR_THINKING,
        HUMOR_THOUGHT_DONE,
        HUMOR_WAITING_USER,
    ];
    assert_eq!(pools.map(|p| p.len()), [34, 35, 20, 15, 25, 15, 15]);
    let mut seen = HashSet::new();
    for line in pools.into_iter().flatten() {
        assert!(!line.trim().is_empty());
        assert!(seen.insert(*line), "duplicate quip: {line}");
    }
    assert_eq!(seen.len(), 159);

    // 2. Deterministic FNV-1a 64 selection & disabled fallback.
    let status_ok = SummaryStatus::new(ToolGroupAggregateStatus::AllSucceeded, 0, 0);
    let q1 = format_collapsed_process_sentence(
        "turn-074",
        status_ok,
        CollapsedProcessHumorContext::default(),
        "标准技术摘要".to_owned(),
        "2 次读文件",
        true,
    );
    let q2 = format_collapsed_process_sentence(
        "turn-074",
        status_ok,
        CollapsedProcessHumorContext::default(),
        "标准技术摘要".to_owned(),
        "2 次读文件",
        true,
    );
    assert_eq!(q1, q2);
    assert_eq!(q1, format!("{} · 2 次读文件", HUMOR_SUCCEEDED[14]));

    let disabled = format_collapsed_process_sentence(
        "turn-074",
        status_ok,
        CollapsedProcessHumorContext::default(),
        "标准技术摘要".to_owned(),
        "2 次读文件",
        false,
    );
    assert_eq!(disabled, "标准技术摘要");

    // 3. Tool group & turn process aggregation.
    let mut edit_rec = sample_tool(
        "t-edit",
        ToolCategory::Edit,
        "edit_file",
        "crates/app-nsh/src/features/cards/mod.rs",
        ToolStatus::Succeeded,
        Some(320),
    );
    edit_rec.payload = ToolPayload::Diff {
        files: vec![UnifiedDiffFile {
            path: "crates/app-nsh/src/features/cards/mod.rs".to_owned(),
            additions: 24,
            deletions: 6,
            hunks: Vec::new(),
            confirmed: true,
        }],
    };
    let records = vec![
        sample_tool(
            "t-reason",
            ToolCategory::Agent,
            "reasoning",
            "思考方案",
            ToolStatus::Succeeded,
            Some(450),
        ),
        sample_tool(
            "t-read",
            ToolCategory::Read,
            "read_file",
            "Cargo.toml",
            ToolStatus::Succeeded,
            Some(230),
        ),
        edit_rec,
    ];
    let group = summarize_tool_call_group(&records);
    assert_eq!(group.total_count, 3);
    assert_eq!(group.status, ToolGroupAggregateStatus::AllSucceeded);
    assert_eq!(group.category_breakdown, "1 次思考 · 1 次读文件 · 1 次编辑");
    assert_eq!(group.diff_stats, Some((24, 6)));
    assert_eq!(group.total_duration_label.as_deref(), Some("1s"));

    let turn_items: Vec<TranscriptItem> = records
        .into_iter()
        .map(TranscriptItem::tool_call)
        .chain(std::iter::once(TranscriptItem::interaction(
            "i-wait",
            sample_approval_card("ia-wait", None),
        )))
        .collect();
    let turn = summarize_turn_process(&turn_items);
    assert_eq!(turn.total_steps, 4);
    assert_eq!(turn.pending_interaction_count, 1);
    let wait_sentence = format_collapsed_turn_process_sentence("turn-w", &turn, true, true, true);
    let wait_quip = wait_sentence.split(" · ").next().unwrap();
    assert!(HUMOR_WAITING_USER.contains(&wait_quip));
}

#[test]
fn card_render_port_smoke_renders_and_reuses_global_toast_only() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, _) = make_test_ctx(model);
    let target = CardTargetContext::local("thr-render");
    let port = card_render_port();

    let approval = sample_approval_card("ia-render", None);
    let _el1 = port.render_interaction_card(&cx, &target, &approval);

    let tool = sample_tool(
        "tool-render",
        ToolCategory::Exec,
        "shell",
        "echo hi",
        ToolStatus::Succeeded,
        Some(12),
    );
    assert!(
        port.render_transcript_card(&cx, &target, &TranscriptItem::tool_call(tool))
            .is_some()
    );
    assert!(
        port.render_transcript_card(&cx, &target, &TranscriptItem::user("u1", "hello", "10:00"))
            .is_none()
    );

    // Copy helper writes to global cx.store.toast with dedup key.
    copy_text_with_toast(&cx.store, "diff-copy:demo", "+hello", "已复制 Diff");
    assert!(cx.store.toast.borrow().is_visible());
    assert_eq!(cx.store.toast.borrow().active_key(), Some("diff-copy:demo"));
}

#[test]
fn static_source_guards_typography_target_context_toast_and_svg_tinting() {
    let prod_files: [(&str, &str); 7] = [
        ("mod.rs", include_str!("mod.rs")),
        ("approval.rs", include_str!("approval.rs")),
        ("question.rs", include_str!("question.rs")),
        ("diff.rs", include_str!("diff.rs")),
        ("plan.rs", include_str!("plan.rs")),
        ("tool_group.rs", include_str!("tool_group.rs")),
        ("humor.rs", include_str!("humor.rs")),
    ];

    let mut total_svg_calls = 0usize;
    for (name, src) in prod_files {
        // 1. Strict CardTargetContext invariant: NEVER read active_thread_id or active_remote_thread.
        assert!(
            !src.contains("active_thread_id"),
            "{name} must NEVER read active_thread_id; use CardTargetContext"
        );
        assert!(
            !src.contains("active_remote_thread"),
            "{name} must NEVER read active_remote_thread; use CardTargetContext"
        );

        // 2. No secondary Toast layer (must reuse global cx.store.toast).
        assert!(
            !src.contains("render_toast_overlay"),
            "{name} must NOT mount its own Toast overlay; reuse cx.store.toast"
        );

        // 3. No heavy floating shadows or duplicate Enter/Space on_key_down on focusable rows.
        assert!(
            !src.contains("sh_floating"),
            "{name} must not introduce heavy sh_floating shadows"
        );
        assert!(
            !src.contains(".on_key_down("),
            "{name} must not bind duplicate .on_key_down on focusable on_press rows"
        );

        // 4. Every direct `svg(...)` call (standalone identifier, excluding `render_card_svg(...)`)
        //    must explicitly apply `.text_color(...)`.
        for (idx, _) in src.match_indices("svg(") {
            let prev_is_ident = idx > 0 && src.as_bytes()[idx - 1].is_ascii_alphanumeric()
                || idx > 0 && src.as_bytes()[idx - 1] == b'_';
            if prev_is_ident {
                continue;
            }
            total_svg_calls += 1;
            let window: String = src[idx..].chars().take(260).collect();
            assert!(
                window.contains(".text_color("),
                "svg(...) in {name} missing explicit .text_color(...): {window}"
            );
        }

        // 5. Typography floor guard: verify every `.text_size(...)` call in production files
        //    only uses `px(ui_px)` / `px(code_px)` (or literals >= 15.0) and never directly uses
        //    `caption_size` or `ui_sm_size`.
        for chunk in src.split(".text_size(").skip(1) {
            let arg = chunk.split(')').next().unwrap_or_default().trim();
            assert!(
                !arg.contains("caption_size") && !arg.contains("ui_sm_size"),
                "{name} must not bypass floor with raw {arg}"
            );
        }
        for chunk in src.split(".text_size(px(").skip(1) {
            let arg = chunk.split(')').next().unwrap_or_default().trim();
            if let Ok(val) = arg.parse::<f32>() {
                assert!(
                    val >= 15.0,
                    "{name} has literal .text_size(px({val})) below 15.0px UI floor"
                );
            }
        }
    }

    assert!(
        total_svg_calls >= 1,
        "expected render_card_svg central svg(...) call"
    );
    let dark = make_test_theme(ThemeMode::Dark);
    let light = make_test_theme(ThemeMode::Light);
    assert!(card_ui_font_px(&dark) >= 15.0);
    assert!(card_ui_font_px(&light) >= 15.0);
    assert!(card_code_font_px(&dark) >= 13.0);
    assert!(card_code_font_px(&light) >= 13.0);
}

#[test]
fn p1_1_local_error_is_fail_closed_under_concurrent_submitting_and_unlocks_when_unique() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, intents) = make_test_ctx(model);
    let domain = card_domain_store(&cx.store);

    let target_a = CardTargetContext::local("thr-A");
    let target_b = CardTargetContext::local("thr-B");
    let card_a = sample_approval_card("ia-A", None);
    let card_b = sample_approval_card("ia-B", None);

    assert_eq!(
        try_submit_approval(&cx, &target_a, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(
        try_submit_approval(&cx, &target_b, &card_b, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(intents.borrow().len(), 2);

    // Concurrent local approvals A & B both Submitting -> bare CoreEvent::Error("ResolveApproval")
    // MUST fail-closed and unlock NEITHER A nor B!
    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveApproval".to_owned(),
            message: "db busy".to_owned(),
        },
    );
    let key_a = InteractionSubmissionKey::from_target(&target_a, &card_a.id);
    let key_b = InteractionSubmissionKey::from_target(&target_b, &card_b.id);
    assert_eq!(
        domain.submission_status(&key_a),
        SubmissionStatus::Submitting
    );
    assert_eq!(
        domain.submission_status(&key_b),
        SubmissionStatus::Submitting
    );
    assert_eq!(
        try_submit_approval(&cx, &target_a, &card_a, true, false),
        SubmitAttempt::AlreadyInFlight
    );

    // Once B settles, only A remains Submitting -> bare ResolveApproval error now uniquely
    // identifies A and unlocks A for explicit retry!
    assert!(domain.settle_interaction(None, None, "thr-B", "ia-B"));
    assert_eq!(domain.submission_status(&key_b), SubmissionStatus::Settled);

    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveApproval".to_owned(),
            message: "harness write failed".to_owned(),
        },
    );
    assert_eq!(
        domain.submission_status(&key_a),
        SubmissionStatus::Failed("harness write failed".to_owned())
    );
    assert_eq!(
        try_submit_approval(&cx, &target_a, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(intents.borrow().len(), 3);
}

#[test]
fn p1_1_remote_error_fail_closed_on_missing_target_multi_interaction_and_multi_workspace() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let (cx, _) = make_test_ctx(model);
    let domain = card_domain_store(&cx.store);

    // 1. Two distinct interaction_ids on the same (host, thread) concurrently Submitting:
    let target = CardTargetContext::remote("host-1", Some("sw-alpha".to_owned()), "same-tid");
    let card_1 = sample_approval_card("ia-1", None);
    let card_2 = sample_approval_card("ia-2", None);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_1, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(
        try_submit_approval(&cx, &target, &card_2, false, false),
        SubmitAttempt::Dispatched
    );

    // Missing target parameter -> fail-closed (unlocks 0 records).
    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveRemoteInteraction".to_owned(),
            message: "generic rpc error".to_owned(),
        },
    );
    let k1 = InteractionSubmissionKey::from_target(&target, "ia-1");
    let k2 = InteractionSubmissionKey::from_target(&target, "ia-2");
    assert_eq!(domain.submission_status(&k1), SubmissionStatus::Submitting);
    assert_eq!(domain.submission_status(&k2), SubmissionStatus::Submitting);

    // Scoped to host-1/same-tid but 2 distinct interactions are in flight -> fail-closed!
    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveRemoteInteraction(host-1/same-tid)".to_owned(),
            message: "rpc timeout".to_owned(),
        },
    );
    assert_eq!(domain.submission_status(&k1), SubmissionStatus::Submitting);
    assert_eq!(domain.submission_status(&k2), SubmissionStatus::Submitting);

    // 2. Different shared_workspace_ids on the same (host-1, same-tid):
    // Settle ia-2 first, then submit same interaction_id on sw-beta so sw-alpha & sw-beta collide.
    assert!(domain.settle_interaction(Some("host-1"), Some("sw-alpha"), "same-tid", "ia-2"));
    let target_ws_b = CardTargetContext::remote("host-1", Some("sw-beta".to_owned()), "same-tid");
    let k_ws_b = InteractionSubmissionKey::from_target(&target_ws_b, "ia-1");
    domain.set_approval_note(k1.clone(), "alpha-note".to_owned());
    domain.set_approval_note(k_ws_b.clone(), "beta-note".to_owned());
    assert_eq!(
        try_submit_approval(&cx, &target_ws_b, &card_1, true, false),
        SubmitAttempt::Dispatched
    );

    // Error on host-1/same-tid has 2 candidates across workspaces -> fail-closed!
    deliver_core_event(
        &cx.store,
        CoreEvent::Error {
            operation: "ResolveRemoteInteraction(host-1/same-tid)".to_owned(),
            message: "ambiguous workspace error".to_owned(),
        },
    );
    assert_eq!(domain.submission_status(&k1), SubmissionStatus::Submitting);
    assert_eq!(
        domain.submission_status(&k_ws_b),
        SubmissionStatus::Submitting
    );

    // Settling sw-alpha strictly settles sw-alpha and clears ONLY sw-alpha's note!
    assert!(domain.settle_interaction(Some("host-1"), Some("sw-alpha"), "same-tid", "ia-1"));
    assert_eq!(domain.submission_status(&k1), SubmissionStatus::Settled);
    assert_eq!(
        domain.submission_status(&k_ws_b),
        SubmissionStatus::Submitting
    );
    assert_eq!(domain.approval_note(&k1), "");
    assert_eq!(domain.approval_note(&k_ws_b), "beta-note");

    // Approval Diff expand keys are isolated across host & shared_workspace_id (P2-2).
    assert_ne!(
        approval_diff_expand_key(&target, "ia-1", 0),
        approval_diff_expand_key(&target_ws_b, "ia-1", 0)
    );
    assert_ne!(
        approval_diff_expand_key(&target, "ia-1", 0),
        approval_diff_expand_key(
            &CardTargetContext::remote("host-2", Some("sw-alpha".to_owned()), "same-tid"),
            "ia-1",
            0
        )
    );
}

#[test]
fn p2_1_unknown_remote_harness_fails_closed_and_hides_session_allow() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("local-codex", HarnessKind::Codex));
    model
        .threads
        .push(make_thread("local-agy", HarnessKind::Agy));
    let (cx, _) = make_test_ctx(model);

    // Known local Codex thread resolves Some(Codex) -> session-allow enabled.
    let known_codex = resolve_target_harness(&cx.store, &CardTargetContext::local("local-codex"));
    assert_eq!(known_codex, Some(HarnessKind::Codex));
    assert!(should_show_session_allow_button(
        known_codex,
        ApprovalTargetKind::Command
    ));

    // Known local Agy thread resolves Some(Agy) -> session-allow disabled.
    let known_agy = resolve_target_harness(&cx.store, &CardTargetContext::local("local-agy"));
    assert_eq!(known_agy, Some(HarnessKind::Agy));
    assert!(!should_show_session_allow_button(
        known_agy,
        ApprovalTargetKind::Command
    ));

    // Remote thread absent from remote_host_states -> None (fail-closed: hides session-allow!).
    let unknown_remote = resolve_target_harness(
        &cx.store,
        &CardTargetContext::remote("host-9", Some("sw-x".to_owned()), "unlisted-agy-tid"),
    );
    assert_eq!(unknown_remote, None);
    assert!(!should_show_session_allow_button(
        unknown_remote,
        ApprovalTargetKind::Command
    ));
}

#[test]
fn p2_4_card_domain_store_caps_tombstones_and_ui_caches_without_evicting_submitting() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let (cx, _) = make_test_ctx(WorkbenchStore::empty_state());
    let domain = card_domain_store(&cx.store);

    // Keep one live Submitting entry pinned at the front.
    let live_key =
        InteractionSubmissionKey::from_target(&CardTargetContext::local("thr-live"), "ia-live");
    assert!(domain.begin_submission(live_key.clone(), SubmissionKind::Approval));

    // Push MAX_CARD_SUBMISSION_RECORDS + 32 settled tombstones.
    for i in 0..(MAX_CARD_SUBMISSION_RECORDS + 32) {
        let tid = format!("thr-{i}");
        let iid = format!("ia-{i}");
        let k = InteractionSubmissionKey::from_target(&CardTargetContext::local(&tid), &iid);
        assert!(domain.begin_submission(k, SubmissionKind::Approval));
        assert!(domain.settle_interaction(None, None, &tid, &iid));
    }

    assert!(domain.submission_count() <= MAX_CARD_SUBMISSION_RECORDS);
    assert_eq!(
        domain.submission_status(&live_key),
        SubmissionStatus::Submitting,
        "bounded eviction must NEVER evict an active Submitting lock"
    );

    // Bounded UI caches cap cleanly at MAX_CARD_UI_CACHE_ENTRIES.
    for i in 0..(MAX_CARD_UI_CACHE_ENTRIES + 25) {
        let _ = domain.toggle_diff_full_expanded(&format!("diff-{i}"));
        let _ = domain.toggle_tool_expanded(&format!("tool-{i}"), false);
        domain.set_tool_output_budget(&format!("budget-{i}"), i + 1);
    }
    assert!(domain.diff_full_expanded_count() <= MAX_CARD_UI_CACHE_ENTRIES);
    assert!(domain.tool_expanded_count() <= MAX_CARD_UI_CACHE_ENTRIES);
    assert!(domain.tool_output_budget_count() <= MAX_CARD_UI_CACHE_ENTRIES);
}

#[test]
fn direct_render_approval_and_question_bodies_and_tool_group_without_lazy_noop() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let (cx, _) = make_test_ctx(WorkbenchStore::empty_state());
    let theme = make_test_theme(ThemeMode::Dark);
    let target = CardTargetContext::remote("host-1", Some("sw-alpha".to_owned()), "thr-direct");

    // 1. Direct render_approval_body across pending (Codex & None harness), submitting, and resolved.
    let diff_file = compute_myers_unified_diff_file("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n", true);
    let approval_detail = ApprovalDetail {
        target: ApprovalTargetKind::FileChange,
        reason: Some("修改核心模块".to_owned()),
        command: Some("apply_patch".to_owned()),
        cwd: Some("/repo".to_owned()),
        diff_files: vec![diff_file],
    };
    let approval_card = InteractionCard {
        id: "ia-direct-app".to_owned(),
        related_tool_id: None,
        title: "文件改动审批".to_owned(),
        summary: "修改 src/lib.rs".to_owned(),
        payload: InteractionPayload::Approval(approval_detail.clone()),
        resolution: None,
    };
    let _el_codex = render_approval_body(
        &cx,
        &theme,
        &target,
        Some(HarnessKind::Codex),
        &approval_card,
        &approval_detail,
        Some("dev-box"),
    );
    let _el_unknown = render_approval_body(
        &cx,
        &theme,
        &target,
        None,
        &approval_card,
        &approval_detail,
        Some("dev-box"),
    );
    let resolved_approval = InteractionCard {
        resolution: Some(InteractionResolution::approved_for_session(Some(
            "放行".to_owned(),
        ))),
        ..approval_card
    };
    let _el_resolved = render_approval_body(
        &cx,
        &theme,
        &target,
        Some(HarnessKind::Codex),
        &resolved_approval,
        &approval_detail,
        None,
    );

    // 2. Direct render_question_body for both single-prompt and multi-prompt cards.
    let single_q_detail = QuestionDetail {
        prompt: "请选择运行模式".to_owned(),
        multi_select: false,
        options: vec![
            QuestionOption {
                id: "fast".to_owned(),
                label: "快速模式".to_owned(),
                description: Some("跳过慢速测试".to_owned()),
            },
            QuestionOption {
                id: "full".to_owned(),
                label: "完整模式".to_owned(),
                description: None,
            },
        ],
        allow_free_text: true,
        multiline: false,
        free_text_placeholder: Some("补充说明".to_owned()),
        draft_selected: vec!["fast".to_owned()],
        draft_free_text: String::new(),
        prompts: Vec::new(),
    };
    let single_q_card = InteractionCard {
        id: "ia-direct-q1".to_owned(),
        related_tool_id: None,
        title: "单问确认".to_owned(),
        summary: "单选 + 补充".to_owned(),
        payload: InteractionPayload::Question(single_q_detail.clone()),
        resolution: None,
    };
    let _el_q1 = render_question_body(&cx, &theme, &target, &single_q_card, &single_q_detail);

    let multi_q_detail = QuestionDetail {
        prompts: vec![QuestionPromptItem {
            id: "p1".to_owned(),
            header: "步骤一".to_owned(),
            question: "填写变更说明".to_owned(),
            is_multi_select: true,
            options: vec![QuestionOption {
                id: "opt-a".to_owned(),
                label: "选项 A".to_owned(),
                description: None,
            }],
            allow_free_text: true,
            multiline: true,
            free_text_placeholder: Some("多行文本".to_owned()),
            selected_option_ids: Vec::new(),
            draft_free_text: String::new(),
        }],
        ..QuestionDetail::default()
    };
    let multi_q_card = InteractionCard {
        id: "ia-direct-q2".to_owned(),
        related_tool_id: None,
        title: "多问确认".to_owned(),
        summary: "多问表单".to_owned(),
        payload: InteractionPayload::Question(multi_q_detail.clone()),
        resolution: None,
    };
    let _el_q2 = render_question_body(&cx, &theme, &target, &multi_q_card, &multi_q_detail);

    // 3. Direct render_tool_call_card + render_tool_call_group_card (dynamic reactive wrapper).
    let records = vec![
        sample_tool(
            "t-g1",
            ToolCategory::Read,
            "read_file",
            "src/lib.rs",
            ToolStatus::Succeeded,
            Some(30),
        ),
        sample_tool(
            "t-g2",
            ToolCategory::Exec,
            "shell",
            "cargo test",
            ToolStatus::Failed,
            Some(120),
        ),
    ];
    let _el_tool = render_tool_call_card(&cx, &theme, &target, &records[0], false);
    let _el_group_collapsed = render_tool_call_group_card(
        &cx,
        &theme,
        &target,
        "grp-1",
        &records,
        false,
        false,
        false,
        None,
        Rc::new(|| {}),
    );
    let _el_group_expanded = render_tool_call_group_card(
        &cx,
        &theme,
        &target,
        "grp-1",
        &records,
        false,
        false,
        true,
        Some("t-g2"),
        Rc::new(|| {}),
    );
}

#[test]
fn p1_07_shared_interaction_lock_unifies_cards_209_and_pending_211_across_directions() {
    use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};

    use crate::bridge::{handle_intent, reduce};
    use crate::contracts::ApprovalDecision;
    use crate::store::{
        ApprovalDispatchOutcome, DirtyFlags, SharedInteractionKey, SharedSubmissionState,
    };

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thr-shared", HarnessKind::Codex));
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        None,
        false,
        false,
    ));
    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    let disconnected_mode = Rc::new(std::cell::Cell::new(false));
    {
        let cmds_c = Rc::clone(&sent_cmds);
        let dc_c = Rc::clone(&disconnected_mode);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if dc_c.get() {
                return Err(CommandSendError::Disconnected);
            }
            cmds_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        store.preflight_review.borrow().clone(),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let ui_emit = Rc::clone(&store);
    let cx = FeatureCtx {
        store: Rc::clone(&store),
        emit: Rc::new(move |intent| handle_intent(&ui_emit, intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);

    let target = CardTargetContext::local("thr-shared");
    let card_1 = sample_approval_card("ia-lock-1", None);
    let card_2 = sample_approval_card("ia-lock-2", None);
    let key_1 = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-shared".to_owned(),
        interaction_id: "ia-lock-1".to_owned(),
    };

    // Direction 1: 209 card submits Approve first -> 211 Pending tries Reject -> blocked!
    assert_eq!(
        try_submit_approval(&cx, &target, &card_1, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(sent_cmds.borrow().len(), 1);
    assert!(store.is_interaction_submitting(&key_1));

    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-shared".to_owned(),
            interaction_id: "ia-lock-1".to_owned(),
            approved: false,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        sent_cmds.borrow().len(),
        1,
        "211 duplicate ResolveApproval must be dropped while 209 submission is InFlight"
    );
    assert!(matches!(
        store
            .transient
            .borrow()
            .last_approval_dispatch_receipt
            .as_ref()
            .map(|r| &r.outcome),
        Some(ApprovalDispatchOutcome::Rejected(_))
    ));

    // Direction 2: 211 Pending submits card_2 first -> 209 card tries opposite decision -> blocked!
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-shared".to_owned(),
            interaction_id: "ia-lock-2".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        sent_cmds.borrow().len(),
        2,
        "distinct interaction_id must proceed independently"
    );
    assert_eq!(
        try_submit_approval(&cx, &target, &card_2, false, false),
        SubmitAttempt::AlreadyInFlight,
        "209 card must see shared InFlight lock acquired by 211 Pending"
    );
    assert_eq!(sent_cmds.borrow().len(), 2);

    // Resolution receipt clears the shared lock for card_1.
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce(
        &store,
        CoreEvent::InteractionResolved {
            updated_thread: make_thread("thr-shared", HarnessKind::Codex),
            interaction_id: "ia-lock-1".to_owned(),
            resolution: InteractionResolution::Approved { note: None },
        },
        &mut dirty,
        &mut effects,
    );
    assert!(!store.is_interaction_submitting(&key_1));
    assert!(store.interaction_submission_state(&key_1).is_none());

    // Transport disconnect immediately marks Failed and permits retry after reconnect.
    let card_3 = sample_approval_card("ia-lock-3", None);
    let key_3 = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-shared".to_owned(),
        interaction_id: "ia-lock-3".to_owned(),
    };
    disconnected_mode.set(true);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_3, true, false),
        SubmitAttempt::FailedImmediate
    );
    assert!(matches!(
        store.interaction_submission_state(&key_3),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(sent_cmds.borrow().len(), 2);

    disconnected_mode.set(false);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_3, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(sent_cmds.borrow().len(), 3);
    assert!(store.is_interaction_submitting(&key_3));
}

#[test]
fn p1_1_approval_backpressure_disconnect_atomic_removal_exhausted_cancel_and_remote_core_error() {
    use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};

    use crate::bridge::{
        MAX_MUTATING_BACKPRESSURE_RETRIES, handle_intent, reduce, retry_backpressured_commands,
    };
    use crate::store::{DirtyFlags, SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thr-bp", HarnessKind::Codex));
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        None,
        false,
        false,
    ));

    // Mode: 0 = Ok(Queued), 1 = Backpressure, 2 = Disconnected
    let mode = Rc::new(std::cell::Cell::new(1u8));
    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let mode_c = Rc::clone(&mode);
        let cmds_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match mode_c.get() {
            0 => {
                cmds_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }
            1 => Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            }),
            _ => Err(CommandSendError::Disconnected),
        }));
    }

    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        store.preflight_review.borrow().clone(),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let ui_emit = Rc::clone(&store);
    let cx = FeatureCtx {
        store: Rc::clone(&store),
        emit: Rc::new(move |intent| handle_intent(&ui_emit, intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);

    let target = CardTargetContext::local("thr-bp");
    let card = sample_approval_card("ia-bp-1", None);
    let key = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-bp".to_owned(),
        interaction_id: "ia-bp-1".to_owned(),
    };

    // Case A: Backpressure -> Disconnect must atomically REMOVE queued approval AND unlock lock,
    // so retrying with opposite decision sends ONLY 1 command (never replays old Approve!).
    assert_eq!(
        try_submit_approval(&cx, &target, &card, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(store.pending_backpressure.borrow().len(), 1);
    assert!(store.is_interaction_submitting(&key));

    // Trigger disconnect during retry -> must atomically remove queued Approve + transition to Failed!
    mode.set(2);
    let _ = retry_backpressured_commands(&store);
    assert!(
        store.pending_backpressure.borrow().is_empty(),
        "disconnect must atomically remove undelivered ResolveApproval from pending_backpressure"
    );
    assert!(
        store.exhausted_backpressure.borrow().is_empty(),
        "disconnect must leave zero undelivered ResolveApproval in exhausted_backpressure"
    );
    assert!(matches!(
        store.interaction_submission_state(&key),
        Some(SharedSubmissionState::Failed(_))
    ));

    // Reconnect and retry via REAL 209 card entrypoint `try_submit_approval` with opposite
    // decision (Reject): must reconcile CardDomainStore, return Dispatched, and deliver ONLY 1 Reject!
    mode.set(0);
    assert_eq!(
        try_submit_approval(&cx, &target, &card, false, false),
        SubmitAttempt::Dispatched,
        "209 card try_submit_approval must reconcile CardDomainStore after async disconnect failure"
    );
    assert_eq!(retry_backpressured_commands(&store), 0);
    assert_eq!(sent_cmds.borrow().len(), 1);
    assert!(matches!(
        &sent_cmds.borrow()[0],
        UiCommand::ResolveApproval {
            approved: false,
            ..
        }
    ));

    // Case B (P1-B): Remote approval hits backpressure exhaustion -> atomically dropped (NEVER
    // trapped in exhausted_backpressure), shared lock immediately transitions to Failed, and
    // retrying via REAL `try_submit_approval` returns Dispatched and sends ONLY 1 new decision!
    let remote_target = CardTargetContext::remote("peer-r", Some("sw-r".to_owned()), "thr-rem");
    let remote_card = sample_approval_card("ia-rem-1", None);
    let remote_key = SharedInteractionKey {
        host_id: Some("peer-r".to_owned()),
        shared_workspace_id: Some("sw-r".to_owned()),
        thread_id: "thr-rem".to_owned(),
        interaction_id: "ia-rem-1".to_owned(),
    };
    mode.set(1);
    assert_eq!(
        try_submit_approval(&cx, &remote_target, &remote_card, true, false),
        SubmitAttempt::Dispatched
    );
    let first_attempt_token = store
        .interaction_submission_attempt_token(&remote_key)
        .expect("InFlight approval must record attempt token");
    for _ in 0..=MAX_MUTATING_BACKPRESSURE_RETRIES {
        let _ = retry_backpressured_commands(&store);
    }
    assert!(
        store.exhausted_backpressure.borrow().is_empty(),
        "exhausted approval must be atomically dropped rather than stranded in exhausted_backpressure"
    );
    assert!(
        matches!(
            store.interaction_submission_state(&remote_key),
            Some(SharedSubmissionState::Failed(_))
        ),
        "exhausted approval must immediately transition shared lock to Failed"
    );
    assert!(store.toast.borrow().is_visible());

    // Retry via REAL 209 card entrypoint with opposite decision on healthy transport -> succeeds
    // and sends ONLY 1 remote decision; old attempt token cannot clobber the new InFlight lock!
    mode.set(0);
    assert_eq!(
        try_submit_approval(&cx, &remote_target, &remote_card, false, false),
        SubmitAttempt::Dispatched,
        "209 card try_submit_approval must succeed immediately after backpressure exhaustion"
    );
    assert_eq!(sent_cmds.borrow().len(), 2);
    assert!(store.is_interaction_submitting(&remote_key));
    assert!(!store.fail_interaction_submission_if_attempt(
        &remote_key,
        first_attempt_token,
        "stale".to_owned(),
    ));
    assert!(store.is_interaction_submitting(&remote_key));

    // Case C: CoreEvent::Error unlocks remote shared lock and allows another real card retry.
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce(
        &store,
        CoreEvent::Error {
            operation: "ResolveRemoteInteraction(peer-r/thr-rem)".to_owned(),
            message: "remote peer timeout".to_owned(),
        },
        &mut dirty,
        &mut effects,
    );
    assert!(matches!(
        store.interaction_submission_state(&remote_key),
        Some(SharedSubmissionState::Failed(ref msg)) if msg == "remote peer timeout"
    ));
    assert_eq!(
        try_submit_approval(&cx, &remote_target, &remote_card, true, false),
        SubmitAttempt::Dispatched
    );
    assert_eq!(sent_cmds.borrow().len(), 3);
}

#[test]
fn b03_accepted_approval_error_never_unlocks_queued_approval_and_verifies_token_before_send() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::cell::Cell;
    use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
    use workbench_core::model::{PendingInteractionKind, PendingInteractionRef};

    use crate::bridge::dispatch::{
        handle_intent, retry_backpressured_commands, withdraw_queued_approval,
    };
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thr-b03", HarnessKind::Codex));
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));

    // Mode: 0 = Ok(Queued), 1 = Backpressure
    let mode = Rc::new(Cell::new(0u8));
    let sent_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    {
        let m_c = Rc::clone(&mode);
        let s_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if m_c.get() == 0 {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            } else {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            }
        }));
    }

    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        Rc::clone(&*store.preflight_review.borrow()),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let store_emit = Rc::clone(&store);
    let cx = FeatureCtx {
        store: Rc::clone(&store),
        emit: Rc::new(move |intent| handle_intent(&store_emit, intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);
    let domain = card_domain_store(&store);

    let target = CardTargetContext::local("thr-b03");
    let card_a = sample_approval_card("ia-a", None);
    let key_a = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-b03".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_b = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-b03".to_owned(),
        interaction_id: "ia-b".to_owned(),
    };

    // Direction 1: 209 card submits A (Accepted by Core), 211 Pending submits B (Backpressured).
    mode.set(0);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    mode.set(1);
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b03".to_owned(),
            interaction_id: "ia-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert!(store.is_interaction_submitting(&key_a));
    assert!(store.is_interaction_submitting(&key_b));
    assert!(store.is_approval_queued_unaccepted(&key_b));
    assert!(!store.is_approval_queued_unaccepted(&key_a));

    // Bare CoreEvent::Error("ResolveApproval") MUST unlock ONLY accepted A and NEVER touch queued B!
    deliver_core_event(
        &store,
        CoreEvent::Error {
            operation: "ResolveApproval".to_owned(),
            message: "approval A failed".to_owned(),
        },
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::Failed(
            "approval A failed".to_owned()
        ))
    );
    assert_eq!(
        domain.submission_status(&InteractionSubmissionKey::from_target(&target, "ia-a")),
        SubmissionStatus::Failed("approval A failed".to_owned())
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight),
        "queued unaccepted approval B must remain InFlight when accepted A errors"
    );

    // Withdraw B while queued, then submit opposite decision on healthy transport -> old decision
    // sends 0 times and new decision sends strictly once!
    assert!(withdraw_queued_approval(&store, &key_b));
    assert!(matches!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::Failed(_))
    ));
    mode.set(0);
    // Simulate a stale queued entry for B with an already-invalidated attempt token sitting in
    // pending_backpressure -> retry_backpressured_commands MUST drop it without calling try_send!
    let stale_cmd = UiCommand::ResolveApproval {
        thread_id: "thr-b03".to_owned(),
        interaction_id: "ia-b".to_owned(),
        approved: true,
        note: None,
    };
    store
        .pending_backpressure
        .borrow_mut()
        .push(crate::store::BackpressuredCommand::new(stale_cmd, false));
    store.record_queued_approval_attempt(key_b.clone(), 999_999);
    let before_sent = sent_cmds.borrow().len();
    assert_eq!(
        retry_backpressured_commands(&store),
        0,
        "stale queued approval whose attempt token is no longer active must NEVER be sent"
    );
    assert_eq!(sent_cmds.borrow().len(), before_sent);

    // Submit fresh opposite decision (approved = false) for B -> sent strictly once.
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b03".to_owned(),
            interaction_id: "ia-b".to_owned(),
            approved: false,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(sent_cmds.borrow().len(), before_sent + 1);
    assert!(matches!(
        sent_cmds.borrow().last(),
        Some(UiCommand::ResolveApproval {
            interaction_id,
            approved: false,
            ..
        }) if interaction_id == "ia-b"
    ));

    // Direction 2 (reverse): 211 Pending holds accepted B, 209 card submits A into backpressure ->
    // bare ResolveApproval error unlocks ONLY B and keeps card A InFlight!
    mode.set(1);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    deliver_core_event(
        &store,
        CoreEvent::Error {
            operation: "ResolveApproval".to_owned(),
            message: "approval B failed".to_owned(),
        },
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::Failed(
            "approval B failed".to_owned()
        ))
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight),
        "queued card A must remain InFlight when accepted 211 approval B errors"
    );
    assert!(withdraw_queued_approval(&store, &key_a));

    // Ambiguous dual-accepted approvals -> bare error marks both uncertain & requests protected
    // HydratePinnedThreads refresh; landing PinnedThreadsHydrated clears resolved ia-b and fails
    // still-pending ia-a!
    mode.set(0);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b03".to_owned(),
            interaction_id: "ia-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let sent_before_ambig = sent_cmds.borrow().len();
    deliver_core_event(
        &store,
        CoreEvent::Error {
            operation: "ResolveApproval".to_owned(),
            message: "ambiguous err".to_owned(),
        },
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight)
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight)
    );
    assert!(
        sent_cmds.borrow()[sent_before_ambig..]
            .iter()
            .any(|c| matches!(c, UiCommand::HydratePinnedThreads { thread_ids } if thread_ids.iter().any(|id| id == "thr-b03"))),
        "ambiguous multi-accepted local error must trigger protected HydratePinnedThreads reconciliation"
    );

    let mut thr_snap = make_thread("thr-b03", HarnessKind::Codex);
    thr_snap.pending_interactions.push(PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "still pending".to_owned(),
    });
    deliver_core_event(
        &store,
        CoreEvent::PinnedThreadsHydrated {
            threads: vec![thr_snap],
        },
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ),
        "still-pending ia-a must transition to Failed after authoritative hydration reconciliation"
    );
    assert!(
        store.interaction_submission_state(&key_b).is_none(),
        "resolved ia-b absent from hydration pending_interactions must clear its shared lock"
    );
}

#[test]
fn b04_and_b05_queued_approval_behind_manual_head_withdraw_and_lagged_channel_close_recovery() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        DraftPayload, InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef,
        ThreadSearchPage,
    };

    use crate::bridge::dispatch::{
        MAX_MUTATING_BACKPRESSURE_RETRIES, dispatch_core_command, handle_intent,
        retry_backpressured_commands, retry_exhausted_commands, withdraw_queued_approval,
    };
    use crate::bridge::pump::PumpDriver;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thr-b045", HarnessKind::Codex));
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));

    let mode = Rc::new(Cell::new(1u8)); // 1 = Backpressure, 0 = Ok
    let sent_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    {
        let m_c = Rc::clone(&mode);
        let s_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if m_c.get() == 0 {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            } else {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            }
        }));
    }

    // 1. B04: Preceding SaveDraft exhausts into exhausted_backpressure -> dismiss toast (5s elapsed)
    //    -> submit approval behind it -> withdraw queued approval -> SaveDraft stays intact ->
    //    retry exhausted SaveDraft -> withdrawn approval sends 0 times!
    let _ = dispatch_core_command(
        &store,
        UiCommand::SaveDraft {
            payload: DraftPayload {
                draft_key: "thr-b045".to_owned(),
                text: "keep-order".to_owned(),
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                version: 1,
            },
        },
    );
    for _ in 0..=MAX_MUTATING_BACKPRESSURE_RETRIES {
        let _ = retry_backpressured_commands(&store);
    }
    assert!(store.has_manual_blocked_write_head());
    let _ = store.toast.borrow_mut().dismiss();

    let key = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-b045".to_owned(),
        interaction_id: "ia-queued".to_owned(),
    };
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b045".to_owned(),
            interaction_id: "ia-queued".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert!(store.is_approval_queued_unaccepted(&key));
    assert!(withdraw_queued_approval(&store, &key));
    assert!(store.has_manual_blocked_write_head());
    assert!(matches!(
        store.interaction_submission_state(&key),
        Some(SharedSubmissionState::Failed(_))
    ));

    mode.set(0);
    let _ = retry_exhausted_commands(&store);
    assert_eq!(sent_cmds.borrow().len(), 1);
    assert!(matches!(sent_cmds.borrow()[0], UiCommand::SaveDraft { .. }));

    // 2. B05: Accepted approval across Lagged -> InitialStateLoaded (still pending => Failed)
    //    and across handle_event_channel_closed (=> Failed, 0 replay).
    let key_lag = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-b045".to_owned(),
        interaction_id: "ia-lag".to_owned(),
    };
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b045".to_owned(),
            interaction_id: "ia-lag".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let mut drv = PumpDriver::new();
    let _ = drv.process_frames(
        &store,
        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
        1,
    );
    let mut thr_still = make_thread("thr-b045", HarnessKind::Codex);
    thr_still.pending_interactions.push(PendingInteractionRef {
        id: "ia-lag".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "pending".to_owned(),
    });
    deliver_core_event(
        &store,
        CoreEvent::InitialStateLoaded(InitialStoreSnapshot {
            projects: Vec::new(),
            threads_page: ThreadSearchPage {
                query: String::new(),
                inbox_only: false,
                threads: vec![thr_still],
                results: Vec::new(),
                total_matches: 1,
                page: 0,
                page_size: 20,
                has_more: false,
            },
            drafts: BTreeMap::new(),
            draft_payloads: BTreeMap::new(),
            native_session_files: BTreeMap::new(),
            thread_worktrees: BTreeMap::new(),
            thread_forks: BTreeMap::new(),
            background_host_mode: false,
            long_session_policy: Default::default(),
            long_session_enabled_threads: Vec::new(),
            local_host_identity: None,
            paired_peers: Vec::new(),
            shared_workspaces: Vec::new(),
            peer_relay_url: None,
            mcp_bridge: Default::default(),
            agy_workspace_commands: BTreeMap::new(),
            slash_templates: Vec::new(),
            harness_defaults: BTreeMap::new(),
        }),
    );
    assert!(matches!(
        store.interaction_submission_state(&key_lag),
        Some(SharedSubmissionState::Failed(_))
    ));

    // Re-submit accepted approval and close event channel -> transitions to Failed, 0 replay.
    let before_close_sends = sent_cmds.borrow().len();
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b045".to_owned(),
            interaction_id: "ia-lag".to_owned(),
            approved: false,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(sent_cmds.borrow().len(), before_close_sends + 1);
    drv.handle_event_channel_closed(&store);
    assert!(matches!(
        store.interaction_submission_state(&key_lag),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(sent_cmds.borrow().len(), before_close_sends + 1);
}

#[test]
fn c03_stale_local_thread_selected_with_in_flight_remote_approval_never_panics() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::TranscriptPage;

    use crate::bridge::dispatch::handle_intent;
    use crate::bridge::pump::PumpDriver;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread("thr-a", HarnessKind::Codex));
    model.threads.push(make_thread("thr-b", HarnessKind::Codex));
    model.active_thread_id = Some("thr-b".to_owned());

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));

    // 1. Submit an accepted remote approval so `accepted_interaction_attempts` is non-empty!
    let remote_key = SharedInteractionKey {
        host_id: Some("peer-c03".to_owned()),
        shared_workspace_id: Some("sw-c03".to_owned()),
        thread_id: "rem-thr".to_owned(),
        interaction_id: "ia-rem".to_owned(),
    };
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-c03".to_owned()),
            shared_workspace_id: Some("sw-c03".to_owned()),
            thread_id: "rem-thr".to_owned(),
            interaction_id: "ia-rem".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        store.interaction_submission_state(&remote_key),
        Some(SharedSubmissionState::InFlight)
    );

    // 2. Select local A then local B so latest_selection points to B.
    handle_intent(
        &store,
        UiIntent::SelectThread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-a".to_owned(),
            target_seq: None,
        },
    );
    handle_intent(
        &store,
        UiIntent::SelectThread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b".to_owned(),
            target_seq: None,
        },
    );

    // 3. Deliver stale ThreadSelected(A): MUST NOT panic on RefCell double borrow, MUST update
    //    A's summary, preserve B's active focus, and leave remote approval lock untouched!
    let mut updated_a = make_thread("thr-a", HarnessKind::Codex);
    updated_a.title = "更新后的标题 A".to_owned();
    let mut drv = PumpDriver::new();
    let _ = drv.process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::ThreadSelected {
                thread: updated_a,
                tail_page: TranscriptPage {
                    thread_id: "thr-a".to_owned(),
                    items: Vec::new(),
                    total_items: 0,
                    earliest_seq: None,
                    latest_seq: None,
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            },
        })],
        1,
    );
    assert_eq!(
        store
            .model
            .borrow()
            .threads
            .iter()
            .find(|t| t.id == "thr-a")
            .expect("thr-a")
            .title,
        "更新后的标题 A"
    );
    assert_eq!(
        store.model.borrow().active_thread_id.as_deref(),
        Some("thr-b")
    );
    assert_eq!(
        store.interaction_submission_state(&remote_key),
        Some(SharedSubmissionState::InFlight)
    );
}

#[test]
fn c04_ambiguous_local_approvals_reconcile_via_protected_hydrate_through_real_pump() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{dispatch_solicited_interaction_reconcile, handle_intent};
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model
        .threads
        .push(make_thread("thr-c04", HarnessKind::Codex));
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    let sent_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    {
        let s_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            s_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }

    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    // 1. Complete cold-start InitialStateLoaded + PinnedThreadsHydrated through the REAL PumpDriver
    //    so `block_unsolicited_idle_initial == true` AND `block_unsolicited_idle_hydrate == true`!
    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };
    let mut cold_thr = make_thread("thr-c04", HarnessKind::Codex);
    cold_thr.pending_interactions.push(PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "A".to_owned(),
    });
    cold_thr.pending_interactions.push(PendingInteractionRef {
        id: "ia-b".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "B".to_owned(),
    });
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![cold_thr.clone()])),
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![cold_thr.clone()],
                },
            }),
        ],
        1,
    );

    // 2. Accept BOTH local approvals A and B, then deliver targetless Error("ResolveApproval").
    let key_a = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-c04".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_b = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-c04".to_owned(),
        interaction_id: "ia-b".to_owned(),
    };
    for ia in ["ia-a", "ia-b"] {
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-c04".to_owned(),
                interaction_id: ia.to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
    }

    let before_err_cmds = sent_cmds.borrow().len();
    let err_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::Error {
                operation: "ResolveApproval".to_owned(),
                message: "ambiguous local failure".to_owned(),
            },
        })],
        2,
    );
    assert_eq!(err_out.solicited_reconciles.len(), 1);
    assert!(
        err_out
            .commands
            .iter()
            .all(|c| !matches!(c, UiCommand::LoadInitialState { .. })),
        "must NOT emit bare LoadInitialState that gets dropped in Idle"
    );

    // Dispatch solicited reconcile (arms single-use protected HydratePinnedThreads permit in RecoveryCoordinator).
    for (ticket, local_ids, remote_targets) in err_out.solicited_reconciles {
        dispatch_solicited_interaction_reconcile(&store, ticket, local_ids, remote_targets);
    }
    assert!(
        sent_cmds.borrow()[before_err_cmds..]
            .iter()
            .any(|c| matches!(c, UiCommand::HydratePinnedThreads { thread_ids } if thread_ids == &vec!["thr-c04".to_owned()])),
        "must dispatch targeted HydratePinnedThreads"
    );

    // 3. Inject an unsolicited stale InitialStateLoaded in Idle: MUST still be DropStale'd!
    let mut bogus_thr = make_thread("thr-c04", HarnessKind::Codex);
    bogus_thr.title = "陈旧快照标题".to_owned();
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::InitialStateLoaded(make_snap(vec![bogus_thr])),
        })],
        3,
    );
    assert_ne!(
        store.model.borrow().threads[0].title,
        "陈旧快照标题",
        "unsolicited InitialStateLoaded in Idle MUST remain DropStale'd"
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight)
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight)
    );

    // 4. Deliver InteractionResolved(B) + protected PinnedThreadsHydrated (A still pending):
    //    B settles cleanly, A unlocks to Failed for explicit retry!
    let mut thr_after_b = make_thread("thr-c04", HarnessKind::Codex);
    thr_after_b
        .pending_interactions
        .push(PendingInteractionRef {
            id: "ia-a".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "A still pending".to_owned(),
        });
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::InteractionResolved {
                    updated_thread: thr_after_b.clone(),
                    interaction_id: "ia-b".to_owned(),
                    resolution: InteractionResolution::Approved { note: None },
                },
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_after_b],
                },
            }),
        ],
        4,
    );
    assert!(
        store.interaction_submission_state(&key_b).is_none(),
        "resolved approval B must clear its lock"
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ),
        "still-pending approval A must unlock to Failed via protected PinnedThreadsHydrated"
    );
}

#[test]
fn c05_remote_approval_and_question_shared_error_strictly_attributed_without_cross_unlock() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::cell::Cell;
    use workbench_core::command::{CommandSendError, SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;

    use crate::bridge::dispatch::{
        handle_intent, retry_backpressured_commands, withdraw_queued_approval,
    };
    use crate::bridge::pump::PumpDriver;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let model = WorkbenchStore::empty_state();
    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));

    let mode = Rc::new(Cell::new(0u8)); // 0 = Ok, 1 = Backpressure
    let sent_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    {
        let m_c = Rc::clone(&mode);
        let s_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if m_c.get() == 0 {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            } else {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            }
        }));
    }

    let ui_emit = Rc::clone(&store);
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        Rc::clone(&*store.preflight_review.borrow()),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let cx = FeatureCtx {
        store: Rc::clone(&store),
        emit: Rc::new(move |intent| handle_intent(&ui_emit, intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);

    let target = CardTargetContext::remote("peer-c05", Some("sw-c05".to_owned()), "thr-c05");
    let card_a = InteractionCard {
        id: "ia-app".to_owned(),
        related_tool_id: None,
        title: "审批 A".to_owned(),
        summary: "审批命令执行".to_owned(),
        payload: InteractionPayload::Approval(ApprovalDetail {
            target: ApprovalTargetKind::Command,
            reason: None,
            command: Some("echo hi".to_owned()),
            cwd: None,
            diff_files: Vec::new(),
        }),
        resolution: None,
    };
    let card_q = InteractionCard {
        id: "ia-q".to_owned(),
        related_tool_id: None,
        title: "问答 Q".to_owned(),
        summary: "选择部署环境".to_owned(),
        payload: InteractionPayload::Question(QuestionDetail {
            prompt: "选择环境".to_owned(),
            options: vec![QuestionOption {
                id: "prod".to_owned(),
                label: "Prod".to_owned(),
                description: None,
            }],
            multi_select: false,
            allow_free_text: false,
            free_text_placeholder: None,
            multiline: false,
            prompts: Vec::new(),
            draft_selected: vec!["prod".to_owned()],
            draft_free_text: String::new(),
        }),
        resolution: None,
    };
    let key_a = SharedInteractionKey {
        host_id: Some("peer-c05".to_owned()),
        shared_workspace_id: Some("sw-c05".to_owned()),
        thread_id: "thr-c05".to_owned(),
        interaction_id: "ia-app".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-c05".to_owned()),
        shared_workspace_id: Some("sw-c05".to_owned()),
        thread_id: "thr-c05".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };

    let mut drv = PumpDriver::new();

    // Case (1): Q accepted, A queued in backpressure -> Error("ResolveRemoteInteraction(peer-c05/thr-c05)")
    //           unlocks ONLY Q; queued A stays InFlight!
    mode.set(0);
    assert_eq!(
        try_submit_question(&cx, &target, &card_q, false),
        SubmitAttempt::Dispatched
    );
    mode.set(1);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    let _ = drv.process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-c05/thr-c05)".to_owned(),
                message: "question failed".to_owned(),
            },
        })],
        1,
    );
    assert!(matches!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight),
        "queued approval A must remain InFlight when accepted question Q fails"
    );
    assert!(withdraw_queued_approval(&store, &key_a));

    // Case (2): A accepted, Q queued in backpressure -> Error unlocks ONLY A; queued Q stays
    //           InFlight, and withdrawing Q guarantees 0 retries sent!
    mode.set(0);
    assert_eq!(
        try_submit_approval(&cx, &target, &card_a, true, false),
        SubmitAttempt::Dispatched
    );
    mode.set(1);
    assert_eq!(
        try_submit_question(&cx, &target, &card_q, false),
        SubmitAttempt::Dispatched
    );
    let _ = drv.process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-c05/thr-c05)".to_owned(),
                message: "approval failed".to_owned(),
            },
        })],
        2,
    );
    assert!(matches!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight),
        "queued question Q must remain InFlight when accepted approval A fails"
    );
    let sent_before_withdraw = sent_cmds.borrow().len();
    assert!(withdraw_queued_approval(&store, &key_q));
    mode.set(0);
    let _ = retry_backpressured_commands(&store);
    assert_eq!(
        sent_cmds.borrow().len(),
        sent_before_withdraw,
        "withdrawn queued question Q must NEVER be sent on backpressure retry"
    );

    // Case (3): Direct dual-accepted fallback (BOTH A and Q accepted on UiStore) -> Error marks
    //           BOTH uncertain & requests remote reopen reconciliation, NEVER blindly unlocking both!
    let tok_a = store
        .begin_interaction_submission_with_token(key_a.clone())
        .expect("acquire A");
    store.mark_interaction_attempt_accepted(key_a.clone(), tok_a);
    let tok_q = store
        .begin_interaction_submission_typed(
            key_q.clone(),
            crate::store::SharedInteractionKind::Question,
        )
        .expect("acquire Q");
    store.mark_interaction_attempt_accepted(key_q.clone(), tok_q);
    let out_both = drv.process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-c05/thr-c05)".to_owned(),
                message: "ambiguous remote error".to_owned(),
            },
        })],
        3,
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight)
    );
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight)
    );
    assert!(store.is_interaction_uncertain(&key_a));
    assert!(store.is_interaction_uncertain(&key_q));
    assert_eq!(out_both.solicited_reconciles.len(), 1);
    assert_eq!(out_both.solicited_reconciles[0].2.len(), 1);
}

#[test]
fn c06_remote_uncertain_stays_locked_against_unrelated_updates_until_authoritative_reopen() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteResyncReason, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_core_command, dispatch_solicited_interaction_reconcile,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.paired_peers.push(PairedPeerRecord {
        host_id: "peer-c06".to_owned(),
        display_name: "Peer C06".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    });
    model
        .threads
        .push(make_thread("thr-local-other", HarnessKind::Codex));
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-c06".to_owned(),
        shared_workspace_id: "sw-c06".to_owned(),
        thread_id: "thr-r".to_owned(),
        title: "远端 C06".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 50,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 2,
    };
    let pending_both = vec![
        PendingInteractionRef {
            id: "ia-1".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "1".to_owned(),
        },
        PendingInteractionRef {
            id: "ia-2".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "2".to_owned(),
        },
    ];
    let empty_page = TranscriptPage {
        thread_id: "thr-r".to_owned(),
        items: Vec::new(),
        total_items: 50,
        earliest_seq: Some(40),
        latest_seq: Some(50),
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
        "peer-c06".to_owned(),
        "Peer C06".to_owned(),
        rem_summary.clone(),
        empty_page.clone(),
        pending_both.clone(),
        1,
    ));

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    // Pre-existing in-flight OpenRemoteThread BEFORE the ambiguous error occurs!
    assert!(
        dispatch_core_command(
            &store,
            UiCommand::OpenRemoteThread {
                host_id: "peer-c06".to_owned(),
                thread_id: "thr-r".to_owned(),
                shared_workspace_id: Some("sw-c06".to_owned()),
                tail_limit: 20,
                stream_queue_capacity: None,
            },
        )
        .is_ok()
    );

    let key_1 = SharedInteractionKey {
        host_id: Some("peer-c06".to_owned()),
        shared_workspace_id: Some("sw-c06".to_owned()),
        thread_id: "thr-r".to_owned(),
        interaction_id: "ia-1".to_owned(),
    };
    let key_2 = SharedInteractionKey {
        host_id: Some("peer-c06".to_owned()),
        shared_workspace_id: Some("sw-c06".to_owned()),
        thread_id: "thr-r".to_owned(),
        interaction_id: "ia-2".to_owned(),
    };
    for key in [&key_1, &key_2] {
        let tok = store
            .begin_interaction_submission_with_token(key.clone())
            .expect("acquire remote lock");
        store.mark_interaction_attempt_accepted(key.clone(), tok);
    }

    // Ambiguous remote error -> marks both uncertain & dispatches reconcile OpenRemoteThread
    // with skip_prior_opens == 1!
    let out_err = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-c06/thr-r)".to_owned(),
                message: "remote ambiguous".to_owned(),
            },
        })],
        1,
    );
    for (ticket, local_ids, remote_targets) in out_err.solicited_reconciles {
        dispatch_solicited_interaction_reconcile(&store, ticket, local_ids, remote_targets);
    }

    // Insert 5 unrelated/stale updates BEFORE the authoritative reconcile reopen arrives:
    // (1) Cached remote OlderHistoryPage while active_remote_thread is live (`applied == true`,
    //     carrying cached pending_both);
    // (2) RemoteThreadResynced with `applied == false` (mismatched target);
    // (3) Unrelated local ThreadSelected;
    // (4) Local-only InitialStateLoaded;
    // (5) Pre-existing stale OpenRemoteThread reply (consumed by skip_prior_opens == 1).
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::RemoteThreadResynced {
                    host_id: "peer-c06".to_owned(),
                    thread_id: "thr-r".to_owned(),
                    items: Vec::new(),
                    latest_seq: Some(50),
                    thread: None,
                    pending_interactions: pending_both.clone(),
                    reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
                },
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::RemoteThreadResynced {
                    host_id: "peer-c06".to_owned(),
                    thread_id: "thr-nonactive".to_owned(),
                    items: Vec::new(),
                    latest_seq: None,
                    thread: None,
                    pending_interactions: pending_both.clone(),
                    reason: RemoteResyncReason::Reconnected,
                },
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::ThreadSelected {
                    thread: make_thread("thr-local-other", HarnessKind::Codex),
                    tail_page: TranscriptPage {
                        thread_id: "thr-local-other".to_owned(),
                        items: Vec::new(),
                        total_items: 0,
                        earliest_seq: None,
                        latest_seq: None,
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    },
                    draft: None,
                    usage: None,
                },
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::InitialStateLoaded(InitialStoreSnapshot {
                    projects: Vec::new(),
                    threads_page: ThreadSearchPage {
                        query: String::new(),
                        inbox_only: false,
                        threads: vec![make_thread("thr-local-other", HarnessKind::Codex)],
                        results: Vec::new(),
                        total_matches: 1,
                        page: 0,
                        page_size: 20,
                        has_more: false,
                    },
                    drafts: BTreeMap::new(),
                    draft_payloads: BTreeMap::new(),
                    native_session_files: BTreeMap::new(),
                    thread_worktrees: BTreeMap::new(),
                    thread_forks: BTreeMap::new(),
                    background_host_mode: false,
                    long_session_policy: Default::default(),
                    long_session_enabled_threads: Vec::new(),
                    local_host_identity: None,
                    paired_peers: vec![PairedPeerRecord {
                        host_id: "peer-c06".to_owned(),
                        display_name: "Peer C06".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: false,
                        updated_at_ms: 1,
                    }],
                    shared_workspaces: Vec::new(),
                    peer_relay_url: None,
                    mcp_bridge: Default::default(),
                    agy_workspace_commands: BTreeMap::new(),
                    slash_templates: Vec::new(),
                    harness_defaults: BTreeMap::new(),
                }),
            }),
            // Pre-existing stale OpenRemoteThread reply (must NOT unlock uncertain locks!).
            SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-c06".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: pending_both.clone(),
                    subscription_id: 2,
                },
            }),
        ],
        2,
    );
    assert_eq!(
        store.interaction_submission_state(&key_1),
        Some(SharedSubmissionState::InFlight),
        "remote uncertain ia-1 MUST stay locked across unrelated/stale updates"
    );
    assert_eq!(
        store.interaction_submission_state(&key_2),
        Some(SharedSubmissionState::InFlight),
        "remote uncertain ia-2 MUST stay locked across unrelated/stale updates"
    );

    // (6) Authoritative reconcile RemoteThreadOpened arrives: ia-2 resolved (absent), ia-1 still
    //     pending -> ia-2 clears cleanly, ia-1 unlocks to Failed for explicit retry!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 7,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-c06".to_owned(),
                thread: rem_summary,
                snapshot: empty_page,
                pending_interactions: vec![PendingInteractionRef {
                    id: "ia-1".to_owned(),
                    kind: PendingInteractionKind::Approval,
                    summary: "still pending".to_owned(),
                }],
                subscription_id: 3,
            },
        })],
        3,
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_1),
            Some(SharedSubmissionState::Failed(_))
        ),
        "authoritative reconcile RemoteThreadOpened must unlock still-pending ia-1"
    );
    assert!(
        store.interaction_submission_state(&key_2).is_none(),
        "authoritative reconcile RemoteThreadOpened must clear resolved ia-2"
    );
}

#[test]
fn e01_lagged_recovery_active_thread_reload_no_refcell_panic() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{dispatch_recovery_command, handle_intent};
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap =
        |threads: Vec<ThreadSummary>, peers: Vec<PairedPeerRecord>| InitialStoreSnapshot {
            projects: Vec::new(),
            threads_page: ThreadSearchPage {
                query: String::new(),
                inbox_only: false,
                threads,
                results: Vec::new(),
                total_matches: 1,
                page: 0,
                page_size: 20,
                has_more: false,
            },
            drafts: BTreeMap::new(),
            draft_payloads: BTreeMap::new(),
            native_session_files: BTreeMap::new(),
            thread_worktrees: BTreeMap::new(),
            thread_forks: BTreeMap::new(),
            background_host_mode: false,
            long_session_policy: Default::default(),
            long_session_enabled_threads: Vec::new(),
            local_host_identity: None,
            paired_peers: peers,
            shared_workspaces: Vec::new(),
            peer_relay_url: None,
            mcp_bridge: Default::default(),
            agy_workspace_commands: BTreeMap::new(),
            slash_templates: Vec::new(),
            harness_defaults: BTreeMap::new(),
        };

    // (a) Local active thread: snapshot already cleared interaction BEFORE ThreadSelected completes
    //     recovery (`pending_lag_active_reload_ticket` is still Some — previously panicked!).
    let mut model_local = WorkbenchStore::empty_state();
    let mut thr_l = make_thread("thr-e01-local", HarnessKind::Codex);
    thr_l.pending_interactions.push(PendingInteractionRef {
        id: "ia-e01-l".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "local".to_owned(),
    });
    model_local.threads.push(thr_l.clone());
    model_local.active_thread_id = Some("thr-e01-local".to_owned());

    let store_local = Rc::new(UiStore::new(
        model_local,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store_local.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
    let drv_local = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv_local, &store_local, None);

    let key_l = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-e01-local".to_owned(),
        interaction_id: "ia-e01-l".to_owned(),
    };
    handle_intent(
        &store_local,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-e01-local".to_owned(),
            interaction_id: "ia-e01-l".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        store_local.interaction_submission_state(&key_l),
        Some(SharedSubmissionState::InFlight)
    );

    let lag_out = drv_local.borrow_mut().process_frames(
        &store_local,
        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
        1,
    );
    for rcmd in lag_out.post_ack_commands {
        let _ = dispatch_recovery_command(&store_local, rcmd);
    }
    let cleared_thr = make_thread("thr-e01-local", HarnessKind::Codex);
    let init_out = drv_local.borrow_mut().process_frames(
        &store_local,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::InitialStateLoaded(make_snap(vec![cleared_thr.clone()], Vec::new())),
        })],
        2,
    );
    assert!(
        store_local.interaction_submission_state(&key_l).is_none(),
        "snapshot cleared interaction lock"
    );
    for rcmd in init_out.recovery_commands {
        let _ = dispatch_recovery_command(&store_local, rcmd);
    }
    let mut seq_l = 3u64;
    if matches!(
        drv_local.borrow().recovery.stage,
        RecoveryStage::AwaitingPinnedHydration { .. }
    ) {
        let hyd_out = drv_local.borrow_mut().process_frames(
            &store_local,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: seq_l,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            seq_l,
        );
        seq_l += 1;
        for rcmd in hyd_out.recovery_commands {
            let _ = dispatch_recovery_command(&store_local, rcmd);
        }
    }
    let _ = drv_local.borrow_mut().process_frames(
        &store_local,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: seq_l,
            event: CoreEvent::ThreadSelected {
                thread: cleared_thr,
                tail_page: TranscriptPage {
                    thread_id: "thr-e01-local".to_owned(),
                    items: Vec::new(),
                    total_items: 0,
                    earliest_seq: None,
                    latest_seq: None,
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            },
        })],
        seq_l,
    );
    assert_eq!(drv_local.borrow().recovery.stage, RecoveryStage::Idle);

    // (b) Local active thread still pending through off-page recovery (InitialStateLoaded does
    //     NOT include `thr-e01-l2`, ThreadSelected carries pending -> unlocks to Failed, 0 panic!).
    let mut model_l2 = WorkbenchStore::empty_state();
    let mut thr_l2 = make_thread("thr-e01-l2", HarnessKind::Codex);
    thr_l2.pending_interactions.push(PendingInteractionRef {
        id: "ia-e01-l2".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "still pending".to_owned(),
    });
    model_l2.threads.push(thr_l2.clone());
    model_l2.active_thread_id = Some("thr-e01-l2".to_owned());
    let store_l2 = Rc::new(UiStore::new(
        model_l2,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store_l2.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
    let drv_l2 = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv_l2, &store_l2, None);
    let key_l2 = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-e01-l2".to_owned(),
        interaction_id: "ia-e01-l2".to_owned(),
    };
    handle_intent(
        &store_l2,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-e01-l2".to_owned(),
            interaction_id: "ia-e01-l2".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let lag_l2 = drv_l2.borrow_mut().process_frames(
        &store_l2,
        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
        1,
    );
    for rcmd in lag_l2.post_ack_commands {
        let _ = dispatch_recovery_command(&store_l2, rcmd);
    }
    let init_l2 = drv_l2.borrow_mut().process_frames(
        &store_l2,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::InitialStateLoaded(make_snap(Vec::new(), Vec::new())),
        })],
        2,
    );
    for rcmd in init_l2.recovery_commands {
        let _ = dispatch_recovery_command(&store_l2, rcmd);
    }
    let mut seq_l2 = 3u64;
    if matches!(
        drv_l2.borrow().recovery.stage,
        RecoveryStage::AwaitingPinnedHydration { .. }
    ) {
        let hyd_l2 = drv_l2.borrow_mut().process_frames(
            &store_l2,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: seq_l2,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            seq_l2,
        );
        seq_l2 += 1;
        for rcmd in hyd_l2.recovery_commands {
            let _ = dispatch_recovery_command(&store_l2, rcmd);
        }
    }
    let _ = drv_l2.borrow_mut().process_frames(
        &store_l2,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: seq_l2,
            event: CoreEvent::ThreadSelected {
                thread: thr_l2,
                tail_page: TranscriptPage {
                    thread_id: "thr-e01-l2".to_owned(),
                    items: Vec::new(),
                    total_items: 0,
                    earliest_seq: None,
                    latest_seq: None,
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            },
        })],
        seq_l2,
    );
    assert_eq!(drv_l2.borrow().recovery.stage, RecoveryStage::Idle);
    assert!(matches!(
        store_l2.interaction_submission_state(&key_l2),
        Some(SharedSubmissionState::Failed(_))
    ));

    // (c) Remote active thread recovery completion -> 0 RefCell panic, unlocks still-pending!
    let peer = PairedPeerRecord {
        host_id: "peer-e01".to_owned(),
        display_name: "Peer E01".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-e01".to_owned(),
        shared_workspace_id: "sw-e01".to_owned(),
        thread_id: "thr-e01-r".to_owned(),
        title: "远端 E01".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 1,
    };
    let pending_r = vec![PendingInteractionRef {
        id: "ia-e01-r".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "remote".to_owned(),
    }];
    let empty_r_page = TranscriptPage {
        thread_id: "thr-e01-r".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let mut model_r = WorkbenchStore::empty_state();
    model_r.paired_peers.push(peer.clone());
    model_r.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
        "peer-e01".to_owned(),
        "Peer E01".to_owned(),
        rem_summary.clone(),
        empty_r_page.clone(),
        pending_r.clone(),
        1,
    ));
    let store_r = Rc::new(UiStore::new(
        model_r,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store_r.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
    let drv_r = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv_r, &store_r, None);
    let key_r = SharedInteractionKey {
        host_id: Some("peer-e01".to_owned()),
        shared_workspace_id: Some("sw-e01".to_owned()),
        thread_id: "thr-e01-r".to_owned(),
        interaction_id: "ia-e01-r".to_owned(),
    };
    handle_intent(
        &store_r,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-e01".to_owned()),
            shared_workspace_id: Some("sw-e01".to_owned()),
            thread_id: "thr-e01-r".to_owned(),
            interaction_id: "ia-e01-r".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let lag_r = drv_r.borrow_mut().process_frames(
        &store_r,
        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
        1,
    );
    for rcmd in lag_r.post_ack_commands {
        let _ = dispatch_recovery_command(&store_r, rcmd);
    }
    let init_r = drv_r.borrow_mut().process_frames(
        &store_r,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::InitialStateLoaded(make_snap(Vec::new(), vec![peer])),
        })],
        2,
    );
    for rcmd in init_r.recovery_commands {
        let _ = dispatch_recovery_command(&store_r, rcmd);
    }
    let mut seq_r = 3u64;
    if matches!(
        drv_r.borrow().recovery.stage,
        RecoveryStage::AwaitingPinnedHydration { .. }
    ) {
        let hyd_r = drv_r.borrow_mut().process_frames(
            &store_r,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: seq_r,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            seq_r,
        );
        seq_r += 1;
        for rcmd in hyd_r.recovery_commands {
            let _ = dispatch_recovery_command(&store_r, rcmd);
        }
    }
    let _ = drv_r.borrow_mut().process_frames(
        &store_r,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: seq_r,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-e01".to_owned(),
                thread: rem_summary.clone(),
                snapshot: empty_r_page.clone(),
                pending_interactions: pending_r.clone(),
                subscription_id: 2,
            },
        })],
        seq_r,
    );
    assert_eq!(drv_r.borrow().recovery.stage, RecoveryStage::Idle);
    // G04: automatic recovery reopen snapshot MUST NOT prematurely unlock a lagged async remote
    // slow write that is still listed pending — keep `InFlight + uncertain` until either its real
    // result arrives or the user explicitly clicks manual refresh!
    assert_eq!(
        store_r.interaction_submission_state(&key_r),
        Some(SharedSubmissionState::InFlight),
        "G04: auto recovery RemoteThreadOpened must keep lagged remote write safely InFlight"
    );
    assert!(
        store_r.is_interaction_uncertain(&key_r),
        "G04: lagged remote write must remain marked uncertain for manual refresh"
    );
    // Explicit manual refresh + authoritative reopen still listing `ia-e01-r` unlocks to Failed!
    assert!(crate::bridge::dispatch::request_manual_interaction_reconcile(&store_r, &key_r));
    seq_r += 1;
    let _ = drv_r.borrow_mut().process_frames(
        &store_r,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: seq_r,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-e01".to_owned(),
                thread: rem_summary,
                snapshot: empty_r_page,
                pending_interactions: pending_r,
                subscription_id: 3,
            },
        })],
        seq_r,
    );
    assert!(matches!(
        store_r.interaction_submission_state(&key_r),
        Some(SharedSubmissionState::Failed(_))
    ));
}

#[test]
fn e04_unsolicited_delegated_child_hydrate_never_steals_reconcile_permit_or_recovery() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{
        dispatch_recovery_command, dispatch_solicited_interaction_reconcile, handle_intent,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 2,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    let mut thr_a = make_thread("thr-e04-a", HarnessKind::Codex);
    thr_a.pending_interactions.push(PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "A".to_owned(),
    });
    let mut thr_b = make_thread("thr-e04-b", HarnessKind::Codex);
    thr_b.pending_interactions.push(PendingInteractionRef {
        id: "ia-b".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "B".to_owned(),
    });
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(thr_a.clone());
    model.threads.push(thr_b.clone());

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    *store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    // 1. Complete cold-start hydration so unsolicited Idle PinnedThreadsHydrated is blocked.
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_a.clone(), thr_b.clone()])),
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone(), thr_b.clone()],
                },
            }),
        ],
        1,
    );

    // 2. Accept approvals on A & B, trigger targetless Error("ResolveApproval") -> arms {A, B} permit.
    let key_a = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-e04-a".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_b = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-e04-b".to_owned(),
        interaction_id: "ia-b".to_owned(),
    };
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-e04-a".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-e04-b".to_owned(),
            interaction_id: "ia-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let err_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::Error {
                operation: "ResolveApproval".to_owned(),
                message: "ambiguous".to_owned(),
            },
        })],
        2,
    );
    for (ticket, local_ids, remote_targets) in err_out.solicited_reconciles {
        dispatch_solicited_interaction_reconcile(&store, ticket, local_ids, remote_targets);
    }

    // 3. Unsolicited delegated child thread X summary arrives BEFORE [A, B]!
    //    MUST NOT steal the {A, B} permit!
    let child_x = make_thread("child-x", HarnessKind::Codex);
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![child_x.clone()],
            },
        })],
        3,
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight)
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight)
    );

    // 4. Genuine [A, B] hydration arrives (B resolved, A still pending) -> accepted & reconciled!
    let thr_b_resolved = make_thread("thr-e04-b", HarnessKind::Codex);
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 5,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a.clone(), thr_b_resolved],
            },
        })],
        4,
    );
    assert!(
        store.interaction_submission_state(&key_b).is_none(),
        "E04: genuine hydration must settle resolved B"
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ),
        "E04: genuine hydration must unlock still-pending A after X failed to steal permit"
    );

    // 5. Recovery phase AwaitingPinnedHydration: unrelated child-x MUST NOT prematurely end stage!
    let mut prefs_with_pin = UiPreferences::default();
    prefs_with_pin
        .pinned_threads
        .insert("local:thr-e04-a".to_owned());
    let lag_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Lagged { missed_from_seq: 6 }],
        5,
    );
    for rcmd in lag_out.post_ack_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let rec_gen = drv.borrow().recovery.current_generation();
    let hydrate_cmd = drv
        .borrow_mut()
        .recovery
        .on_initial_state_loaded(rec_gen, &prefs_with_pin)
        .expect("must enter AwaitingPinnedHydration for pinned thr-e04-a");
    assert!(matches!(
        drv.borrow().recovery.stage,
        RecoveryStage::AwaitingPinnedHydration { .. }
    ));
    let _ = dispatch_recovery_command(&store, hydrate_cmd);
    // Unrelated child-x arrives mid-recovery -> stage MUST stay AwaitingPinnedHydration!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 11,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![child_x],
            },
        })],
        7,
    );
    assert!(
        matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ),
        "E04: unrelated child-x must NOT prematurely complete AwaitingPinnedHydration"
    );
    // Real pinned hydration arrives -> cleanly completes recovery to Idle!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 12,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a],
            },
        })],
        8,
    );
    assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
}

#[test]
fn e05_background_remote_reconcile_never_closes_active_remote_b_until_user_returns_to_a() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::cell::Cell;
    use workbench_core::command::{CommandSendError, SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, PendingInteractionKind, PendingInteractionRef, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_solicited_interaction_reconcile, handle_intent, retry_backpressured_commands,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-e05".to_owned(),
        display_name: "Peer E05".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let make_summary = |tid: &str| RemoteThreadSummary {
        host_id: "peer-e05".to_owned(),
        shared_workspace_id: "sw-e05".to_owned(),
        thread_id: tid.to_owned(),
        title: format!("远端 {tid}"),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let make_page = |tid: &str| TranscriptPage {
        thread_id: tid.to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.paired_peers.push(peer);
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
        "peer-e05".to_owned(),
        "Peer E05".to_owned(),
        make_summary("thr-a"),
        make_page("thr-a"),
        Vec::new(),
        1,
    ));

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    let bp_on = Rc::new(Cell::new(false));
    let open_a_count = Rc::new(Cell::new(0usize));
    {
        let bp_c = Rc::clone(&bp_on);
        let oa_c = Rc::clone(&open_a_count);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if bp_c.get() {
                return Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                });
            }
            if let UiCommand::OpenRemoteThread {
                host_id, thread_id, ..
            } = &cmd
                && host_id == "peer-e05"
                && thread_id == "thr-a"
            {
                oa_c.set(oa_c.get() + 1);
            }
            Ok(SendDisposition::Queued)
        }));
    }
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    // Direct dual-accepted ambiguity on thr-a.
    let key_1 = SharedInteractionKey {
        host_id: Some("peer-e05".to_owned()),
        shared_workspace_id: Some("sw-e05".to_owned()),
        thread_id: "thr-a".to_owned(),
        interaction_id: "ia-1".to_owned(),
    };
    let key_2 = SharedInteractionKey {
        host_id: Some("peer-e05".to_owned()),
        shared_workspace_id: Some("sw-e05".to_owned()),
        thread_id: "thr-a".to_owned(),
        interaction_id: "ia-2".to_owned(),
    };
    for key in [&key_1, &key_2] {
        let tok = store
            .begin_interaction_submission_with_token(key.clone())
            .expect("acquire");
        store.mark_interaction_attempt_accepted(key.clone(), tok);
    }

    // (a) Path 1: while viewing thr-a, reconcile OpenRemoteThread(thr-a) hits backpressure ->
    //     user switches to thr-b -> retry_backpressured_commands MUST prune OpenRemoteThread(thr-a)
    //     and defer its ticket instead of closing thr-b!
    bp_on.set(true);
    let err_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-e05/thr-a)".to_owned(),
                message: "ambiguous on A".to_owned(),
            },
        })],
        1,
    );
    for (ticket, local_ids, remote_targets) in err_out.solicited_reconciles {
        dispatch_solicited_interaction_reconcile(&store, ticket, local_ids, remote_targets);
    }
    bp_on.set(false);

    // User switches to remote B and opens B!
    handle_intent(
        &store,
        UiIntent::SelectThread {
            host_id: Some("peer-e05".to_owned()),
            shared_workspace_id: Some("sw-e05".to_owned()),
            thread_id: "thr-b".to_owned(),
            target_seq: None,
        },
    );
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-e05".to_owned(),
                thread: make_summary("thr-b"),
                snapshot: make_page("thr-b"),
                pending_interactions: Vec::new(),
                subscription_id: 2,
            },
        })],
        2,
    );
    let _ = retry_backpressured_commands(&store);
    assert_eq!(
        open_a_count.get(),
        0,
        "E05: backpressured reconcile OpenRemoteThread(thr-a) MUST NOT fire after switching to B"
    );

    // (b) Path 2: direct background reconcile while user is viewing B MUST also send 0 opens!
    let ticket_bg = store.next_reconcile_ticket();
    dispatch_solicited_interaction_reconcile(
        &store,
        ticket_bg,
        Vec::new(),
        vec![(
            "peer-e05".to_owned(),
            Some("sw-e05".to_owned()),
            "thr-a".to_owned(),
        )],
    );
    assert_eq!(
        open_a_count.get(),
        0,
        "E05: direct background reconcile MUST NOT send OpenRemoteThread(thr-a) while viewing B"
    );
    assert_eq!(
        store
            .model
            .borrow()
            .active_remote_thread
            .as_ref()
            .map(|v| v.summary.thread_id.as_str()),
        Some("thr-b"),
        "E05: active remote view B must remain intact"
    );
    assert!(store.is_interaction_uncertain(&key_1));
    assert!(store.is_interaction_uncertain(&key_2));

    // (c) User explicitly returns to thr-a -> deferred ticket activates & settles cleanly!
    handle_intent(
        &store,
        UiIntent::SelectThread {
            host_id: Some("peer-e05".to_owned()),
            shared_workspace_id: Some("sw-e05".to_owned()),
            thread_id: "thr-a".to_owned(),
            target_seq: None,
        },
    );
    assert_eq!(open_a_count.get(), 1);
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-e05".to_owned(),
                thread: make_summary("thr-a"),
                snapshot: make_page("thr-a"),
                pending_interactions: vec![PendingInteractionRef {
                    id: "ia-1".to_owned(),
                    kind: PendingInteractionKind::Approval,
                    summary: "still pending".to_owned(),
                }],
                subscription_id: 3,
            },
        })],
        3,
    );
    assert!(store.interaction_submission_state(&key_2).is_none());
    assert!(matches!(
        store.interaction_submission_state(&key_1),
        Some(SharedSubmissionState::Failed(_))
    ));
}

#[test]
fn e06_remote_interactions_serialize_single_flight_and_protect_in_flight_writes() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, PendingInteractionKind, PendingInteractionRef, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_solicited_interaction_reconcile, handle_intent, withdraw_queued_approval,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::contracts::{ApprovalDecision, QuestionSubmission};
    use crate::store::{SharedInteractionKey, SharedInteractionKind, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-e06".to_owned(),
        display_name: "Peer E06".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-e06".to_owned(),
        shared_workspace_id: "sw-e06".to_owned(),
        thread_id: "thr-e06".to_owned(),
        title: "远端 E06".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 2,
    };
    let empty_page = TranscriptPage {
        thread_id: "thr-e06".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let mut model = WorkbenchStore::empty_state();
    model.paired_peers.push(peer);
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
        "peer-e06".to_owned(),
        "Peer E06".to_owned(),
        rem_summary.clone(),
        empty_page.clone(),
        Vec::new(),
        1,
    ));

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    let sent_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    {
        let s_c = Rc::clone(&sent_cmds);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            s_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    let key_a = SharedInteractionKey {
        host_id: Some("peer-e06".to_owned()),
        shared_workspace_id: Some("sw-e06".to_owned()),
        thread_id: "thr-e06".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-e06".to_owned()),
        shared_workspace_id: Some("sw-e06".to_owned()),
        thread_id: "thr-e06".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };

    // Part 1a (A -> Q): strictly single-flight; A errors -> unlocks ONLY A and promotes Q!
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-e06".to_owned()),
            shared_workspace_id: Some("sw-e06".to_owned()),
            thread_id: "thr-e06".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-e06".to_owned()),
            shared_workspace_id: Some("sw-e06".to_owned()),
            thread_id: "thr-e06".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    assert_eq!(
        sent_cmds.borrow().len(),
        1,
        "E06: second remote write Q must serialize locally while A is in flight"
    );
    assert!(store.is_approval_queued_unaccepted(&key_q));

    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-e06/thr-e06)".to_owned(),
                message: "A failed".to_owned(),
            },
        })],
        1,
    );
    assert!(matches!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(
        sent_cmds.borrow().len(),
        2,
        "E06: Q must auto-promote once A settles"
    );
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight)
    );
    assert!(!store.is_approval_queued_unaccepted(&key_q));

    // Part 1b (Q in-flight -> A queued -> withdraw Q? No, settle Q then test Q->A + F12 withdraw):
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::RemoteInteractionResolved {
                host_id: "peer-e06".to_owned(),
                thread_id: "thr-e06".to_owned(),
                interaction_id: "ia-q".to_owned(),
                resolved: true,
                already_resolved: false,
                resolution: Some(InteractionResolution::Submitted {
                    selected_options: vec!["opt-1".to_owned()],
                    free_text: None,
                }),
                state: ThreadRunState::Idle,
                pending_interactions: Vec::new(),
            },
        })],
        2,
    );
    assert!(store.interaction_submission_state(&key_q).is_none());

    // Submit Q first, then A -> Q fails -> unlocks ONLY Q and promotes A!
    let sends_before_qa = sent_cmds.borrow().len();
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-e06".to_owned()),
            shared_workspace_id: Some("sw-e06".to_owned()),
            thread_id: "thr-e06".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-e06".to_owned()),
            shared_workspace_id: Some("sw-e06".to_owned()),
            thread_id: "thr-e06".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(sent_cmds.borrow().len(), sends_before_qa + 1);
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-e06/thr-e06)".to_owned(),
                message: "Q failed".to_owned(),
            },
        })],
        3,
    );
    assert!(matches!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(sent_cmds.borrow().len(), sends_before_qa + 2);
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight)
    );
    // Queue Q behind in-flight A, then withdraw Q -> F12 question copy + 0 network sends!
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-e06".to_owned()),
            shared_workspace_id: Some("sw-e06".to_owned()),
            thread_id: "thr-e06".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    assert!(withdraw_queued_approval(&store, &key_q));
    assert!(matches!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::Failed(ref msg)) if msg.contains("问答提交")
    ));
    // Clear A to prepare Part 2 cleanly.
    let _ = store.clear_interaction_submission(&key_a);
    let _ = store.clear_interaction_submission(&key_q);

    // Part 2: Direct dual-accepted injection (A & Q both in flight on wire) -> 1 Error -> early
    //         RemoteThreadOpened still containing [A, Q] MUST NOT unlock either while Q is still
    //         in flight -> RemoteInteractionResolved(Q) settles Q AND immediately unlocks A!
    let tok_a = store
        .begin_interaction_submission_with_token(key_a.clone())
        .expect("acquire A");
    store.mark_interaction_attempt_accepted(key_a.clone(), tok_a);
    let tok_q = store
        .begin_interaction_submission_typed(key_q.clone(), SharedInteractionKind::Question)
        .expect("acquire Q");
    store.mark_interaction_attempt_accepted(key_q.clone(), tok_q);

    let out_amb = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-e06/thr-e06)".to_owned(),
                message: "A failed while Q in flight".to_owned(),
            },
        })],
        4,
    );
    for (ticket, local_ids, remote_targets) in out_amb.solicited_reconciles {
        dispatch_solicited_interaction_reconcile(&store, ticket, local_ids, remote_targets);
    }

    // Early reconcile snapshot arrives BEFORE Q reaches peer -> still lists BOTH A and Q!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 5,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-e06".to_owned(),
                thread: rem_summary,
                snapshot: empty_page,
                pending_interactions: vec![
                    PendingInteractionRef {
                        id: "ia-a".to_owned(),
                        kind: PendingInteractionKind::Approval,
                        summary: "A".to_owned(),
                    },
                    PendingInteractionRef {
                        id: "ia-q".to_owned(),
                        kind: PendingInteractionKind::Question,
                        summary: "Q".to_owned(),
                    },
                ],
                subscription_id: 2,
            },
        })],
        5,
    );
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight),
        "E06: MUST NOT unlock A prematurely while 1 write is still in flight"
    );
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight),
        "E06: MUST NOT unlock in-flight write Q prematurely on early snapshot"
    );

    // Q completes on the wire -> Q clears AND A immediately unlocks to Failed!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 6,
            event: CoreEvent::RemoteInteractionResolved {
                host_id: "peer-e06".to_owned(),
                thread_id: "thr-e06".to_owned(),
                interaction_id: "ia-q".to_owned(),
                resolved: true,
                already_resolved: false,
                resolution: Some(InteractionResolution::Submitted {
                    selected_options: vec!["opt-1".to_owned()],
                    free_text: None,
                }),
                state: ThreadRunState::Idle,
                pending_interactions: Vec::new(),
            },
        })],
        6,
    );
    assert!(
        store.interaction_submission_state(&key_q).is_none(),
        "E06: resolved Q must clear cleanly"
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ),
        "E06: once Q settles and unsettled writes hit 0, failed A must immediately unlock"
    );
}

#[test]
fn g03_recovery_pinned_hydration_blocks_same_batch_before_dispatch_and_refetches_uncovered_b() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{dispatch_recovery_command, handle_intent};
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    let thr_a = make_thread("thr-g03-a", HarnessKind::Codex);
    let mut thr_b = make_thread("thr-g03-b", HarnessKind::Codex);
    thr_b.pending_interactions.push(PendingInteractionRef {
        id: "ia-g03-b".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Off-page B approval".to_owned(),
    });
    let thr_page0 = make_thread("thr-g03-p0", HarnessKind::Codex);

    let mut prefs = UiPreferences::default();
    prefs.pinned_threads.insert("local:thr-g03-a".to_owned());
    prefs.session_tabs.push("local:thr-g03-a".to_owned());
    prefs.session_tabs.push("local:thr-g03-b".to_owned());
    crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(thr_page0.clone());
    model.threads.push(thr_a.clone());
    model.threads.push(thr_b.clone());

    let store = Rc::new(UiStore::new(
        model,
        None,
        prefs,
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let h_c = Rc::clone(&sent_hydrates);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                h_c.borrow_mut().push(thread_ids);
            }
            Ok(SendDisposition::Queued)
        }));
    }
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    let key_b = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-g03-b".to_owned(),
        interaction_id: "ia-g03-b".to_owned(),
    };
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-g03-b".to_owned(),
            interaction_id: "ia-g03-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight)
    );

    // Sub-case 1 (Before dispatch, SAME batch):
    // Lagged -> `[InitialStateLoaded(page0 without B), PinnedThreadsHydrated([A])]` in ONE batch!
    let lag_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
        1,
    );
    for rcmd in lag_out.post_ack_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let batch1 = drv.borrow_mut().process_frames(
        &store,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_page0.clone()])),
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone()],
                },
            }),
        ],
        2,
    );
    assert!(
        matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ),
        "G03: same-batch [A] BEFORE HydratePinnedThreads([A, B]) is dispatched MUST NOT end AwaitingPinnedHydration"
    );
    assert!(
        store
            .session_tabs
            .borrow()
            .tabs
            .iter()
            .any(|k| k == "local:thr-g03-b"),
        "G03: same-batch [A] must NOT prematurely prune B's session tab"
    );
    assert_eq!(batch1.recovery_commands.len(), 1);
    for rcmd in batch1.recovery_commands {
        assert!(drv.borrow().recovery.is_command_valid(&rcmd));
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    assert_eq!(sent_hydrates.borrow().len(), 1);
    assert!(sent_hydrates.borrow()[0].iter().any(|id| id == "thr-g03-a"));
    assert!(sent_hydrates.borrow()[0].iter().any(|id| id == "thr-g03-b"));

    // Sub-case 2a (After acceptance, partial delegated summary `[A]` arrives FIRST):
    // MUST stay in `AwaitingPinnedHydration`, preserve B's tab & lag ticket, and emit 1 bounded
    // refetch for `[B]`! Then full `[A, B]` arrives -> unlocks B to Failed and completes to Idle!
    let partial_out = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a.clone()],
            },
        })],
        3,
    );
    assert!(
        matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ),
        "G03: partial [A] after acceptance MUST keep AwaitingPinnedHydration active for B"
    );
    assert!(
        *store.pending_initial_hydration.borrow(),
        "G03: partial [A] must keep pending_initial_hydration == true"
    );
    assert!(
        store
            .session_tabs
            .borrow()
            .tabs
            .iter()
            .any(|k| k == "local:thr-g03-b"),
        "G03: partial [A] must NOT prune B's session tab"
    );
    assert_eq!(
        partial_out.recovery_commands.len(),
        1,
        "G03: partial [A] must emit 1 bounded refetch for remaining uncovered [B]"
    );
    for rcmd in partial_out.recovery_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    assert_eq!(
        sent_hydrates.borrow().last(),
        Some(&vec!["thr-g03-b".to_owned()])
    );

    // Full [A, B] arrives -> unlocks B to Failed, preserves B's tab, finishes recovery to Idle!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 5,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a.clone(), thr_b.clone()],
            },
        })],
        4,
    );
    assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
    assert!(!*store.pending_initial_hydration.borrow());
    assert!(matches!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert!(
        store
            .session_tabs
            .borrow()
            .tabs
            .iter()
            .any(|k| k == "local:thr-g03-b")
    );

    // Sub-case 2b (Archived/absent B): partial `[A]` arrives -> refetch `[B]` returns empty `[]`
    // -> clears B's lingering lock and completes to Idle without deadlocking!
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-g03-b".to_owned(),
            interaction_id: "ia-g03-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    let lag2 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Lagged { missed_from_seq: 6 }],
        5,
    );
    for rcmd in lag2.post_ack_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let init2 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 7,
            event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_page0.clone()])),
        })],
        6,
    );
    for rcmd in init2.recovery_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let partial2 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 8,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a.clone()],
            },
        })],
        7,
    );
    for rcmd in partial2.recovery_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 9,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: Vec::new(),
            },
        })],
        8,
    );
    assert_eq!(
        drv.borrow().recovery.stage,
        RecoveryStage::Idle,
        "G03: empty reply for archived B must cleanly finish AwaitingPinnedHydration (no hang)"
    );
    assert!(
        store.interaction_submission_state(&key_b).is_none(),
        "G03: archived/absent B must clear its lingering local interaction lock"
    );

    // Sub-case 2c (R-213m P1-2): `prefs` contains `{A, B}`, `InitialStateLoaded` page 0 directly
    // contains active `A` while `B` is archived (holding an accepted uncertain local approval lock):
    // `HydratePinnedThreads([A, B])` returns `[A]` -> MUST NOT be dropped as `DropStale` by E04!
    // Emits 1 bounded refetch `[B]` -> returns `[]` -> cleanly reaches `Idle` with 0 timeout,
    // `pending_initial_hydration == false`, `B`'s lock cleared, and `B`'s archived tab pruned!
    let mut prefs_2c = UiPreferences::default();
    prefs_2c.pinned_threads.insert("local:thr-g03-a".to_owned());
    prefs_2c.session_tabs.push("local:thr-g03-a".to_owned());
    prefs_2c.session_tabs.push("local:thr-g03-b".to_owned());
    crate::theme::preferences::reset_test_ui_preferences(prefs_2c);
    store.model.borrow_mut().threads.push(thr_b);
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-g03-b".to_owned(),
            interaction_id: "ia-g03-b".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    assert_eq!(
        store.interaction_submission_state(&key_b),
        Some(SharedSubmissionState::InFlight)
    );
    let lag3 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Lagged {
            missed_from_seq: 10,
        }],
        9,
    );
    for rcmd in lag3.post_ack_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    let init3 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 11,
            event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_page0, thr_a.clone()])),
        })],
        10,
    );
    assert_eq!(init3.recovery_commands.len(), 1);
    for rcmd in init3.recovery_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    sent_hydrates.borrow_mut().clear();
    // Core filters archived B and returns `[A]` (where A was already on page 0!).
    let hyd3 = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 12,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: vec![thr_a],
            },
        })],
        11,
    );
    assert_eq!(
        hyd3.recovery_commands.len(),
        1,
        "P1-2: [A] matching requested_recovery_hydrate_ids MUST NOT be dropped as DropStale; must emit 1 bounded [B] refetch"
    );
    for rcmd in hyd3.recovery_commands {
        let _ = dispatch_recovery_command(&store, rcmd);
    }
    assert_eq!(
        sent_hydrates.borrow().last(),
        Some(&vec!["thr-g03-b".to_owned()])
    );
    // Refetch `[B]` returns `[]` -> immediate clean completion to Idle with 0 timeout!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 13,
            event: CoreEvent::PinnedThreadsHydrated {
                threads: Vec::new(),
            },
        })],
        12,
    );
    assert_eq!(
        drv.borrow().recovery.stage,
        RecoveryStage::Idle,
        "P1-2: recovery must reach Idle cleanly without waiting for timeout"
    );
    assert!(
        !*store.pending_initial_hydration.borrow(),
        "P1-2: pending_initial_hydration must reset to false on completion"
    );
    assert!(
        store.interaction_submission_state(&key_b).is_none(),
        "P1-2: archived B's lingering local approval lock must be cleared"
    );
    assert!(
        !store
            .session_tabs
            .borrow()
            .tabs
            .iter()
            .any(|k| k == "local:thr-g03-b"),
        "P1-2: archived B's stale session tab must be pruned on completion"
    );
}

#[test]
fn g04_and_h09_h11_h12_lagged_remote_slow_write_protection_and_question_channel_close_copy() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_recovery_command, handle_intent, request_manual_interaction_reconcile,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::{ApprovalDecision, PageConsumer, QuestionSubmission};
    use crate::store::{
        ActivePageRequest, PageDirection, SharedInteractionKey, SharedInteractionKind,
        SharedSubmissionState,
    };

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-g04".to_owned(),
        display_name: "Peer G04".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-g04".to_owned(),
        shared_workspace_id: "sw-g04".to_owned(),
        thread_id: "thr-g04".to_owned(),
        title: "远端 G04".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 2,
    };
    let empty_page = TranscriptPage {
        thread_id: "thr-g04".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let both_pending = vec![
        PendingInteractionRef {
            id: "ia-a".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Approval A".to_owned(),
        },
        PendingInteractionRef {
            id: "ia-q".to_owned(),
            kind: PendingInteractionKind::Question,
            summary: "Question Q".to_owned(),
        },
    ];
    let make_snap = || InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads: Vec::new(),
            results: Vec::new(),
            total_matches: 0,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: vec![peer.clone()],
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.paired_peers.push(peer.clone());
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
        "peer-g04".to_owned(),
        "Peer G04".to_owned(),
        rem_summary.clone(),
        empty_page.clone(),
        both_pending.clone(),
        1,
    ));

    let store = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1280.0,
        800.0,
        false,
        None,
        false,
        false,
    ));
    let sent_writes = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let sw_c = Rc::clone(&sent_writes);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if let UiCommand::ResolveRemoteInteraction { interaction_id, .. } = cmd {
                sw_c.borrow_mut().push(interaction_id);
            }
            Ok(SendDisposition::Queued)
        }));
    }
    let drv = Rc::new(RefCell::new(PumpDriver::new()));
    install_driver_recovery_hooks(&drv, &store, None);

    let key_a = SharedInteractionKey {
        host_id: Some("peer-g04".to_owned()),
        shared_workspace_id: Some("sw-g04".to_owned()),
        thread_id: "thr-g04".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-g04".to_owned()),
        shared_workspace_id: Some("sw-g04".to_owned()),
        thread_id: "thr-g04".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };

    let run_lagged_reopen = |seq_base: u64| {
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged {
                missed_from_seq: seq_base,
            }],
            seq_base,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: seq_base + 1,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            seq_base + 1,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: seq_base + 2,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-g04".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: both_pending.clone(),
                    subscription_id: seq_base + 2,
                },
            })],
            seq_base + 2,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
    };

    // Branch 1: A accepted + Q serialized -> Lagged + reopen still listing [A, Q] ->
    //           A stays InFlight+uncertain, Q stays queued (0 sends) -> delayed A success
    //           clears A AND promotes Q!
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);

    run_lagged_reopen(10);
    assert_eq!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::InFlight),
        "G04: auto recovery reopen must NOT unlock slow remote write A"
    );
    assert!(store.is_interaction_uncertain(&key_a));
    assert_eq!(
        *sent_writes.borrow(),
        vec!["ia-a".to_owned()],
        "G04: Q must stay serialized locally (0 sends) while slow write A is unresolved"
    );

    // Delayed A succeeds -> A clears AND Q auto-promotes (+1 send)!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 13,
            event: CoreEvent::RemoteInteractionResolved {
                host_id: "peer-g04".to_owned(),
                thread_id: "thr-g04".to_owned(),
                interaction_id: "ia-a".to_owned(),
                resolved: true,
                already_resolved: false,
                resolution: Some(InteractionResolution::Approved { note: None }),
                state: ThreadRunState::Idle,
                pending_interactions: vec![both_pending[1].clone()],
            },
        })],
        13,
    );
    assert!(store.interaction_submission_state(&key_a).is_none());
    assert_eq!(
        *sent_writes.borrow(),
        vec!["ia-a".to_owned(), "ia-q".to_owned()],
        "G04: Q must auto-promote once slow write A succeeds"
    );
    let _ = store.clear_interaction_submission(&key_q);
    sent_writes.borrow_mut().clear();

    // Branch 2: A accepted + Q serialized -> Lagged + reopen still listing [A, Q] ->
    //           delayed ID-less Error("ResolveRemoteInteraction(H/T)") unlocks ONLY A,
    //           then promotes Q (+1 send) and Q stays InFlight (NEVER killed by A's error)!
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    run_lagged_reopen(30);
    assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);

    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 33,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-g04/thr-g04)".to_owned(),
                message: "late A network error".to_owned(),
            },
        })],
        33,
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(ref msg)) if msg.contains("late A network error")
        ),
        "G04: delayed A error must unlock ONLY A"
    );
    assert_eq!(
        *sent_writes.borrow(),
        vec!["ia-a".to_owned(), "ia-q".to_owned()],
        "G04: Q must promote strictly AFTER A's error is consumed"
    );
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight),
        "G04: promoted Q must stay InFlight (never killed by A's error)"
    );
    let _ = store.clear_interaction_submission(&key_a);
    let _ = store.clear_interaction_submission(&key_q);
    sent_writes.borrow_mut().clear();

    // Branch 3 (Manual refresh + H12 coalescing + late slow error absorption + H11 local page
    // invalidation when manually refreshing a non-active remote target):
    handle_intent(
        &store,
        UiIntent::ResolveApproval(ApprovalDecision {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-a".to_owned(),
            approved: true,
            for_session: false,
            note: None,
        }),
    );
    handle_intent(
        &store,
        UiIntent::SubmitQuestion(QuestionSubmission {
            host_id: Some("peer-g04".to_owned()),
            shared_workspace_id: Some("sw-g04".to_owned()),
            thread_id: "thr-g04".to_owned(),
            interaction_id: "ia-q".to_owned(),
            selected_options: vec!["opt-1".to_owned()],
            free_text: None,
            multi_answers: Vec::new(),
            cancelled: false,
        }),
    );
    run_lagged_reopen(50);

    // Simulate viewing a local thread with queued local Transcript page before manual refresh (H11).
    {
        let mut coord = store.page_coordinator.borrow_mut();
        let g = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
        coord.queued_older_transcript = Some(ActivePageRequest {
            consumer: PageConsumer::Transcript,
            host_id: None,
            thread_id: "thr-local-old".to_owned(),
            direction: PageDirection::Older,
            cursor_seq: 20,
            limit: 50,
            until_seq: None,
            generation: g,
        });
    }
    *store.latest_selection.borrow_mut() = Some(crate::store::LatestSelectionTarget::Thread {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-local-old".to_owned(),
        target_local_seq: None,
        generation: 1,
    });
    assert!(request_manual_interaction_reconcile(&store, &key_a));
    assert!(
        store
            .page_coordinator
            .borrow()
            .queued_older_transcript
            .is_none(),
        "H11: manual reconcile switching to non-active remote target must invalidate local Transcript pagination"
    );
    // Second consecutive manual refresh coalesces skip=0 ticket (H12)!
    assert!(request_manual_interaction_reconcile(&store, &key_a));
    assert_eq!(
        store
            .transient
            .borrow()
            .accepted_remote_reconcile_opens
            .get(&("peer-g04".to_owned(), "thr-g04".to_owned()))
            .map(std::collections::VecDeque::len),
        Some(1),
        "H12: consecutive skip=0 manual reconcile opens must coalesce to a single max ticket"
    );
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 53,
            event: CoreEvent::RemoteThreadOpened {
                host_id: "peer-g04".to_owned(),
                thread: rem_summary,
                snapshot: empty_page,
                pending_interactions: both_pending,
                subscription_id: 53,
            },
        })],
        53,
    );
    assert!(matches!(
        store.interaction_submission_state(&key_a),
        Some(SharedSubmissionState::Failed(_))
    ));
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight)
    );
    // Super-slow A now errors AFTER Q was promoted -> absorbed without killing Q!
    let _ = drv.borrow_mut().process_frames(
        &store,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 54,
            event: CoreEvent::Error {
                operation: "ResolveRemoteInteraction(peer-g04/thr-g04)".to_owned(),
                message: "super slow A error".to_owned(),
            },
        })],
        54,
    );
    assert_eq!(
        store.interaction_submission_state(&key_q),
        Some(SharedSubmissionState::InFlight),
        "G04: late error from manually unlocked slow A MUST NOT blindly kill promoted Q"
    );

    // Branch 4 (H09): channel closed distinguishes Question vs Approval copy!
    let key_local_a = SharedInteractionKey {
        host_id: None,
        shared_workspace_id: None,
        thread_id: "thr-h09".to_owned(),
        interaction_id: "ia-h09-a".to_owned(),
    };
    let tok_la = store
        .begin_interaction_submission_typed(key_local_a.clone(), SharedInteractionKind::Approval)
        .expect("acquire local approval");
    store.mark_interaction_attempt_accepted(key_local_a.clone(), tok_la);
    drv.borrow_mut().handle_event_channel_closed(&store);
    assert!(
        matches!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::Failed(ref msg)) if msg.contains("问答提交")
        ),
        "H09: channel close must report question-specific copy for accepted Question"
    );
    assert!(
        matches!(
            store.interaction_submission_state(&key_local_a),
            Some(SharedSubmissionState::Failed(ref msg)) if msg.contains("审批")
        ),
        "H09: channel close must keep approval copy for accepted Approval"
    );
}

#[test]
fn i02_recovery_hydration_multi_delegated_summaries_and_256_root_chunking() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{dispatch_recovery_command, handle_intent};
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::{MAX_CORE_HYDRATE_ROOT_BATCH, RecoveryStage};
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    // -------------------------------------------------------------------------
    // Sub-case A (I02): Two pinned delegated children A, B + off-page active tab C (with cache
    // and accepted uncertain local approval lock):
    // Initial [A, B, C] accepted -> [A] -> refetch [B, C] accepted -> [B] -> C MUST NOT be marked
    // absent (cache, tab, lock 100% intact; refetches [C]) -> real [B, C] unlocks C to Failed!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-i02-p0", HarnessKind::Codex);
        let thr_a = make_thread("thr-i02-a", HarnessKind::Codex);
        let thr_b = make_thread("thr-i02-b", HarnessKind::Codex);
        let mut thr_c = make_thread("thr-i02-c", HarnessKind::Codex);
        thr_c.pending_interactions.push(PendingInteractionRef {
            id: "ia-i02-c".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Off-page active C approval".to_owned(),
        });

        let mut prefs = UiPreferences::default();
        prefs.pinned_threads.insert("local:thr-i02-a".to_owned());
        prefs.pinned_threads.insert("local:thr-i02-b".to_owned());
        prefs.session_tabs.push("local:thr-i02-c".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_a.clone());
        model.threads.push(thr_b.clone());
        model.threads.push(thr_c.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-i02-c".to_owned(),
            interaction_id: "ia-i02-c".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-i02-c".to_owned(),
                interaction_id: "ia-i02-c".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight)
        );

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // 1st delegated summary `[A]` -> stays AwaitingPinnedHydration, refetches `[B, C]`.
        let out_a = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone()],
                },
            })],
            3,
        );
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ));
        assert_eq!(out_a.recovery_commands.len(), 1);
        for rcmd in out_a.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // 2nd delegated summary `[B]` -> MUST NOT mark C absent; cache/tab/lock stay 100% intact,
        // and emits refetch `[C]`!
        let out_b = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_b.clone()],
                },
            })],
            4,
        );
        assert!(
            matches!(
                drv.borrow().recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ),
            "I02: 2nd delegated summary [B] must keep AwaitingPinnedHydration open for active C"
        );
        assert!(*store.pending_initial_hydration.borrow());
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-i02-c"),
            "I02: C cache must NOT be evicted on 2nd non-empty partial summary"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-i02-c"),
            "I02: C session tab must NOT be pruned on 2nd non-empty partial summary"
        );
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight),
            "I02: C uncertain approval lock must remain InFlight until C is authoritatively covered"
        );
        assert_eq!(out_b.recovery_commands.len(), 1);
        for rcmd in out_b.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            sent_hydrates.borrow().last(),
            Some(&vec!["thr-i02-c".to_owned()])
        );

        // Real `[B, C]` arrives -> C unlocks to Failed, C cache & tab stay intact, stage -> Idle!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_b, thr_c],
                },
            })],
            5,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(!*store.pending_initial_hydration.borrow());
        assert!(matches!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-i02-c")
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-i02-c")
        );
    }

    // -------------------------------------------------------------------------
    // Sub-case B (I02 > 256 roots chunking): 257 off-page local IDs where the first 256 are
    // archived (`[]`) and the 257th (`thr-chunk-257`) is active with an uncertain local lock!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-chunk-p0", HarnessKind::Codex);
        let mut thr_257 = make_thread("thr-chunk-257", HarnessKind::Codex);
        thr_257.pending_interactions.push(PendingInteractionRef {
            id: "ia-chunk-257".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "257th active thread approval".to_owned(),
        });

        let mut prefs = UiPreferences::default();
        for idx in 1..=257usize {
            prefs
                .pinned_threads
                .insert(format!("local:thr-chunk-{idx:03}"));
        }
        prefs.session_tabs.push("local:thr-chunk-257".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_257.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_257 = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-chunk-257".to_owned(),
            interaction_id: "ia-chunk-257".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-chunk-257".to_owned(),
                interaction_id: "ia-chunk-257".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            sent_hydrates.borrow()[0].len(),
            MAX_CORE_HYDRATE_ROOT_BATCH,
            "I02: first HydratePinnedThreads chunk must be strictly capped at 256 roots"
        );
        assert!(
            !sent_hydrates.borrow()[0]
                .iter()
                .any(|id| id == "thr-chunk-257"),
            "I02: 257th root must wait for chunk 2"
        );

        // Chunk 1 returns `[]` (all 256 archived): MUST NOT mark unqueried 257th absent;
        // automatically dispatches chunk 2 `["thr-chunk-257"]`!
        let chunk1_out = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            3,
        );
        assert!(
            matches!(
                drv.borrow().recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ),
            "I02: empty chunk 1 must continue to chunk 2 for unqueried 257th root"
        );
        assert_eq!(
            store.interaction_submission_state(&key_257),
            Some(SharedSubmissionState::InFlight),
            "I02: unqueried 257th thread lock must NOT be cleared by chunk 1 empty reply"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-chunk-257")
        );
        assert_eq!(chunk1_out.recovery_commands.len(), 1);
        for rcmd in chunk1_out.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            sent_hydrates.borrow().last(),
            Some(&vec!["thr-chunk-257".to_owned()])
        );

        // Chunk 2 returns active `[thr-chunk-257]` -> unlocks 257th to Failed, keeps tab/cache,
        // and reaches Idle!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_257],
                },
            })],
            4,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(matches!(
            store.interaction_submission_state(&key_257),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-chunk-257")
        );
    }
}

#[test]
fn i03_i04_j09_j10_j12_remote_write_conservation_ticket_merge_and_closed_reopen() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{CommandSendError, SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_recovery_command, handle_intent, request_manual_interaction_reconcile,
        retry_backpressured_commands,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::{ApprovalDecision, QuestionSubmission};
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-i34".to_owned(),
        display_name: "Peer I34".to_owned(),
        cert_sha256: "fp".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-i34".to_owned(),
        shared_workspace_id: "sw-i34".to_owned(),
        thread_id: "thr-i34".to_owned(),
        title: "远端 I03/I04".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 3,
    };
    let empty_page = TranscriptPage {
        thread_id: "thr-i34".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let item_a = PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval A".to_owned(),
    };
    let item_q = PendingInteractionRef {
        id: "ia-q".to_owned(),
        kind: PendingInteractionKind::Question,
        summary: "Question Q".to_owned(),
    };
    let item_r = PendingInteractionRef {
        id: "ia-r".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval R".to_owned(),
    };
    let make_snap = || InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads: Vec::new(),
            results: Vec::new(),
            total_matches: 0,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: vec![peer.clone()],
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };
    let make_store = |pending: Vec<PendingInteractionRef>| {
        let mut model = WorkbenchStore::empty_state();
        model.paired_peers.push(peer.clone());
        model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
            "peer-i34".to_owned(),
            "Peer I34".to_owned(),
            rem_summary.clone(),
            empty_page.clone(),
            pending,
            1,
        ));
        Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ))
    };

    let key_a = SharedInteractionKey {
        host_id: Some("peer-i34".to_owned()),
        shared_workspace_id: Some("sw-i34".to_owned()),
        thread_id: "thr-i34".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-i34".to_owned()),
        shared_workspace_id: Some("sw-i34".to_owned()),
        thread_id: "thr-i34".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };
    let key_r = SharedInteractionKey {
        host_id: Some("peer-i34".to_owned()),
        shared_workspace_id: Some("sw-i34".to_owned()),
        thread_id: "thr-i34".to_owned(),
        interaction_id: "ia-r".to_owned(),
    };

    // -------------------------------------------------------------------------
    // Part 1 (I03 + J12): A's failure really lost in Lagged -> manual unlock A -> Q promoted ->
    // ONLY Q's real Error arrives (keep connection LIVE!) -> manual refresh Q cleanly unlocks Q
    // to Failed, promotes R (+1 send), and R resolves cleanly! Also validates J12 real
    // `RemoteThreadClosed -> RemoteThreadOpened` sequence with `latest_selection == None`!
    // -------------------------------------------------------------------------
    {
        let all_three = vec![item_a.clone(), item_q.clone(), item_r.clone()];
        let store = make_store(all_three.clone());
        let sent_writes = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let sw_c = Rc::clone(&sent_writes);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::ResolveRemoteInteraction { interaction_id, .. } = cmd {
                    sw_c.borrow_mut().push(interaction_id);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        // Submit A (accepted), Q (serialized), R (serialized).
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-i34".to_owned()),
                shared_workspace_id: Some("sw-i34".to_owned()),
                thread_id: "thr-i34".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-i34".to_owned()),
                shared_workspace_id: Some("sw-i34".to_owned()),
                thread_id: "thr-i34".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["yes".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-i34".to_owned()),
                shared_workspace_id: Some("sw-i34".to_owned()),
                thread_id: "thr-i34".to_owned(),
                interaction_id: "ia-r".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);
        assert!(store.latest_selection.borrow().is_none());

        // Lagged + InitialStateLoaded + real Core `RemoteThreadClosed -> RemoteThreadOpened` (J12)!
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadClosed {
                        host_id: "peer-i34".to_owned(),
                        thread_id: "thr-i34".to_owned(),
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-i34".to_owned(),
                        thread: rem_summary.clone(),
                        snapshot: empty_page.clone(),
                        pending_interactions: all_three.clone(),
                        subscription_id: 42,
                    },
                }),
            ],
            3,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert_eq!(
            store
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .map(|v| v.subscription_id),
            Some(42),
            "J12: cold-start real Closed -> Opened with latest_selection==None must still refresh active remote view"
        );
        assert_eq!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::InFlight)
        );

        // User manually refreshes A -> A unlocks to Failed, Q auto-promotes (+1 send)!
        assert!(request_manual_interaction_reconcile(&store, &key_a));
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-i34".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: all_three.clone(),
                    subscription_id: 43,
                },
            })],
            4,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned()]
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );

        // ONLY Q's real network error arrives (A's error was genuinely dropped during Lagged).
        // Keep connection LIVE! Q becomes InFlight+uncertain (shielding the slow-A case),
        // AND remote_unsettled_write_counts drops to 0 so manual refresh on Q is NOT deadlocked!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-i34/thr-i34)".to_owned(),
                    message: "real Q network error".to_owned(),
                },
            })],
            5,
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );
        assert!(store.is_interaction_uncertain(&key_q));
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned()]
        );

        // User manually refreshes Q -> Q unlocks to Failed (retryable) AND R auto-promotes (+1 send)!
        assert!(request_manual_interaction_reconcile(&store, &key_q));
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 7,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-i34".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: all_three,
                    subscription_id: 44,
                },
            })],
            6,
        );
        assert!(
            matches!(
                store.interaction_submission_state(&key_q),
                Some(SharedSubmissionState::Failed(_))
            ),
            "I03: manual refresh on Q after absorbed error must cleanly unlock Q to Failed (no deadlock)"
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()],
            "I03: successor R must auto-promote once Q unlocks"
        );
        assert_eq!(
            store.interaction_submission_state(&key_r),
            Some(SharedSubmissionState::InFlight)
        );

        // R succeeds cleanly on the live connection!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 8,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-i34".to_owned(),
                    thread_id: "thr-i34".to_owned(),
                    interaction_id: "ia-r".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_a.clone(), item_q.clone()],
                },
            })],
            7,
        );
        assert!(
            store.interaction_submission_state(&key_r).is_none(),
            "I03: promoted successor R must settle cleanly"
        );
    }

    // -------------------------------------------------------------------------
    // Part 2 (I04): Auto recovery reopen snapshot contains ONLY `[Q]` (A already cleared on peer,
    // so UI clears A and promotes Q), THEN A's late ID-less RPC Error arrives!
    // Q MUST NOT be prematurely killed; keep connection LIVE and verify BOTH Q real success AND Q real failure!
    // -------------------------------------------------------------------------
    for q_succeeds in [true, false] {
        let store = make_store(vec![item_a.clone(), item_q.clone()]);
        let sent_writes = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let sw_c = Rc::clone(&sent_writes);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::ResolveRemoteInteraction { interaction_id, .. } = cmd {
                    sw_c.borrow_mut().push(interaction_id);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-i34".to_owned()),
                shared_workspace_id: Some("sw-i34".to_owned()),
                thread_id: "thr-i34".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-i34".to_owned()),
                shared_workspace_id: Some("sw-i34".to_owned()),
                thread_id: "thr-i34".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["opt-1".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );
        assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        // Authoritative reopen snapshot lists ONLY `[Q]` (no A) -> A clears via `to_clear`
        // AND reserves 1 late-error budget; Q auto-promotes!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-i34".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_q.clone()],
                    subscription_id: 50,
                },
            })],
            3,
        );
        assert!(store.interaction_submission_state(&key_a).is_none());
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned()]
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );

        // Late ID-less RPC Error from A arrives -> absorbed! Q stays InFlight!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-i34/thr-i34)".to_owned(),
                    message: "late A read-response timeout".to_owned(),
                },
            })],
            4,
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight),
            "I04(q_succeeds={q_succeeds}): A's late error after to_clear MUST NOT unlock promoted Q"
        );

        // Keep connection LIVE and verify Q's real terminal outcome!
        if q_succeeds {
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::RemoteInteractionResolved {
                        host_id: "peer-i34".to_owned(),
                        thread_id: "thr-i34".to_owned(),
                        interaction_id: "ia-q".to_owned(),
                        resolved: true,
                        already_resolved: false,
                        resolution: Some(InteractionResolution::Submitted {
                            selected_options: vec!["opt-1".to_owned()],
                            free_text: None,
                        }),
                        state: ThreadRunState::Idle,
                        pending_interactions: Vec::new(),
                    },
                })],
                5,
            );
            assert!(
                store.interaction_submission_state(&key_q).is_none(),
                "I04: real Q success must clear Q cleanly"
            );
        } else {
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::Error {
                        operation: "ResolveRemoteInteraction(peer-i34/thr-i34)".to_owned(),
                        message: "real Q error".to_owned(),
                    },
                })],
                5,
            );
            assert!(
                matches!(
                    store.interaction_submission_state(&key_q),
                    Some(SharedSubmissionState::Failed(ref m)) if m.contains("real Q error")
                ),
                "I04: 2nd Error (Q's real failure) must cleanly unlock Q to Failed"
            );
        }
    }

    // -------------------------------------------------------------------------
    // Part 3 (J09 + J10): Local manual reconcile leaves 0 manual tickets; disconnected remote
    // manual reconcile cleans up its ticket; manual ticket coalesced with newer non-manual
    // `skip=0` or `queued + deferred` ticket retains manual privilege with zero stale marks!
    // -------------------------------------------------------------------------
    {
        let store = make_store(vec![item_a.clone()]);
        let sink_mode = Rc::new(std::cell::Cell::new(0u8)); // 0=ok, 1=backpressure, 2=disconnected
        {
            let mode_c = Rc::clone(&sink_mode);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match mode_c.get() {
                1 => Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                }),
                2 => Err(CommandSendError::Disconnected),
                _ => Ok(SendDisposition::Queued),
            }));
        }

        // J09-1: Local manual reconcile MUST NOT insert into `manual_reconcile_tickets`.
        let local_key = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-local-j09".to_owned(),
            interaction_id: "ia-local-j09".to_owned(),
        };
        assert!(request_manual_interaction_reconcile(&store, &local_key));
        assert!(
            store.transient.borrow().manual_reconcile_tickets.is_empty(),
            "J09: local manual reconcile must not leak into manual_reconcile_tickets"
        );

        // J09-2: Disconnected remote send race cleans up its manual ticket.
        sink_mode.set(2);
        assert!(request_manual_interaction_reconcile(&store, &key_a));
        assert!(
            store.transient.borrow().manual_reconcile_tickets.is_empty(),
            "J09: disconnected remote reconcile dispatch must remove its manual ticket"
        );
        *store.transport_disconnected.borrow_mut() = false;
        sink_mode.set(0);

        // J10-1: Manual ticket `t1` followed by newer non-manual `skip=0` ticket `t2` retains
        // manual privilege on `t2` with zero stale `t1` leftover!
        let t1 = store.next_reconcile_ticket();
        store.record_manual_reconcile_ticket(t1);
        store.record_accepted_remote_reconcile_open(
            "peer-i34".to_owned(),
            "thr-i34".to_owned(),
            0,
            t1,
        );
        let t2 = store.next_reconcile_ticket();
        store.record_accepted_remote_reconcile_open(
            "peer-i34".to_owned(),
            "thr-i34".to_owned(),
            0,
            t2,
        );
        {
            let tr = store.transient.borrow();
            assert!(!tr.manual_reconcile_tickets.contains(&t1));
            assert!(
                tr.manual_reconcile_tickets.contains(&t2),
                "J10: newer non-manual skip=0 ticket must inherit manual privilege from t1"
            );
            assert_eq!(tr.manual_reconcile_tickets.len(), 1);
        }
        store
            .transient
            .borrow_mut()
            .manual_reconcile_tickets
            .clear();
        store
            .transient
            .borrow_mut()
            .accepted_remote_reconcile_opens
            .clear();

        // J10-2: Queued manual ticket `t3` + newer deferred non-manual ticket `t4` merged in
        // `retry_backpressured_commands` retains manual privilege on `t4`!
        sink_mode.set(1);
        assert!(request_manual_interaction_reconcile(&store, &key_a));
        let t3 = *store
            .transient
            .borrow()
            .manual_reconcile_tickets
            .iter()
            .next()
            .expect("J10: queued manual ticket t3");
        let t4 = store.next_reconcile_ticket();
        assert!(t4 > t3);
        store.defer_remote_reconcile_ticket("peer-i34".to_owned(), "thr-i34".to_owned(), t4);
        sink_mode.set(0);
        assert_eq!(retry_backpressured_commands(&store), 1);
        {
            let tr = store.transient.borrow();
            assert!(!tr.manual_reconcile_tickets.contains(&t3));
            assert!(
                tr.manual_reconcile_tickets.contains(&t4),
                "J10: queued+deferred merge in retry_backpressured_commands must transfer manual privilege to t4"
            );
            assert_eq!(tr.manual_reconcile_tickets.len(), 1);
        }

        // L09-1: Async `OpenRemoteThread` error pops front `skip == 0` ticket AND removes its
        // manual flag while preserving other valid manual tickets!
        let keep_manual = store.next_reconcile_ticket();
        store.record_manual_reconcile_ticket(keep_manual);
        store.on_remote_open_error("peer-i34", "thr-i34");
        {
            let tr = store.transient.borrow();
            assert!(
                !tr.manual_reconcile_tickets.contains(&t4),
                "L09: failed accepted manual reopen ticket t4 must be removed on OpenRemoteThread error"
            );
            assert!(
                tr.manual_reconcile_tickets.contains(&keep_manual),
                "L09: unrelated valid manual ticket must remain intact"
            );
        }

        // L09-2: Early-return `tracked.is_empty()` in `reconcile_remote_thread_interactions_with_pending`
        // cleans up `confirmed_ticket` from `manual_reconcile_tickets` while preserving others!
        let early_manual = store.next_reconcile_ticket();
        store.record_manual_reconcile_ticket(early_manual);
        assert_eq!(
            store.reconcile_remote_thread_interactions_with_pending(
                "peer-i34",
                Some("sw-i34"),
                "thr-i34",
                &[],
                Some(early_manual),
            ),
            0
        );
        {
            let tr = store.transient.borrow();
            assert!(
                !tr.manual_reconcile_tickets.contains(&early_manual),
                "L09: early-return empty tracked reconcile must purge consumed manual ticket"
            );
            assert!(
                tr.manual_reconcile_tickets.contains(&keep_manual),
                "L09: other valid manual ticket must remain intact after early-return cleanup"
            );
        }

        // L11: Explicit selection switch and unrelated `RemoteThreadClosed` MUST clear
        // `reopening_active_remote_without_selection` so a stale reopen cannot reclaim focus!
        store
            .transient
            .borrow_mut()
            .reopening_active_remote_without_selection =
            Some(("peer-i34".to_owned(), "thr-i34".to_owned()));
        deliver_core_event(
            &store,
            CoreEvent::RemoteThreadClosed {
                host_id: "peer-other".to_owned(),
                thread_id: "thr-other".to_owned(),
            },
        );
        assert!(
            store
                .transient
                .borrow()
                .reopening_active_remote_without_selection
                .is_none(),
            "L11: any RemoteThreadClosed must clear stale reopening_active_remote_without_selection"
        );
        store
            .transient
            .borrow_mut()
            .reopening_active_remote_without_selection =
            Some(("peer-i34".to_owned(), "thr-i34".to_owned()));
        handle_intent(
            &store,
            UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-local-l11".to_owned(),
                target_seq: None,
            },
        );
        assert!(
            store
                .transient
                .borrow()
                .reopening_active_remote_without_selection
                .is_none(),
            "L11: explicit SelectThread must clear reopening_active_remote_without_selection"
        );
    }
}

#[test]
fn k02_l12_recovery_hydrate_fifo_chunk_dedup_solicited_interleave_and_17th_partial_exit() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{
        dispatch_recovery_command, dispatch_solicited_interaction_reconcile, handle_intent,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::{
        MAX_CORE_HYDRATE_ROOT_BATCH, MAX_PARTIAL_HYDRATE_REFETCHES, RecoveryStage,
    };
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    // -------------------------------------------------------------------------
    // Sub-case 1a (K02): 256 archived roots X + active tab C (with cache, persisted tab, and
    // Lagged uncertain approval lock) + delegated target D + interleaved solicited reconcile on
    // archived thread Z!
    // Sequence: R0(X) accepted -> Solicited(Z) accepted -> [D] (0 duplicate R1(X)!) -> [] (R0(X))
    //           -> R1([C]) accepted -> [] (Solicited(Z): clears Z only, C 100% intact!) -> [C] -> Idle!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-k02-p0", HarnessKind::Codex);
        let mut thr_c = make_thread("thr-k02-z-c", HarnessKind::Codex);
        thr_c.pending_interactions.push(PendingInteractionRef {
            id: "ia-k02-c".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Active C approval".to_owned(),
        });
        let thr_d = make_thread("thr-k02-z-d", HarnessKind::Codex);

        let mut prefs = UiPreferences::default();
        for idx in 1..=256usize {
            prefs
                .pinned_threads
                .insert(format!("local:thr-k02-a-{idx:03}"));
        }
        prefs.pinned_threads.insert("local:thr-k02-z-d".to_owned());
        prefs.session_tabs.push("local:thr-k02-z-c".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_c.clone());
        model.threads.push(thr_d.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02-z-c".to_owned(),
            interaction_id: "ia-k02-c".to_owned(),
        };
        let key_z = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02-z-sol".to_owned(),
            interaction_id: "ia-k02-z".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02-z-c".to_owned(),
                interaction_id: "ia-k02-c".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(sent_hydrates.borrow().len(), 1);
        assert_eq!(sent_hydrates.borrow()[0].len(), MAX_CORE_HYDRATE_ROOT_BATCH);

        // Interleave one non-recovery solicited reconcile read for archived thread `Z`
        // (submitted mid-recovery so `Z` is NOT part of `expected_recovery_hydrate_ids`).
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02-z-sol".to_owned(),
                interaction_id: "ia-k02-z".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let ticket_z = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_z,
            vec!["thr-k02-z-sol".to_owned()],
            Vec::new(),
        );
        assert_eq!(sent_hydrates.borrow().len(), 2);

        // Delegated summary `[D]` (outside chunk X) arrives before R0(X) finishes:
        // MUST NOT emit a duplicate R1(X) while R0(X) is still in flight!
        let out_d = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_d],
                },
            })],
            3,
        );
        assert!(
            out_d.recovery_commands.is_empty(),
            "K02: off-chunk delegated [D] must NOT duplicate in-flight R0(X)"
        );
        assert_eq!(sent_hydrates.borrow().len(), 2);

        // 1st empty reply (from R0(X)): marks X absent, emits R1([C]).
        let out_r0 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            4,
        );
        assert_eq!(out_r0.recovery_commands.len(), 1);
        for rcmd in out_r0.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            sent_hydrates.borrow().last(),
            Some(&vec!["thr-k02-z-c".to_owned()])
        );

        // 2nd empty reply (from Solicited(Z) in Core FIFO order, AFTER R1([C]) accepted!):
        // MUST settle Z only and NEVER evict active C's cache, tab, persisted prefs, or lock!
        let out_z = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            5,
        );
        assert!(out_z.recovery_commands.is_empty());
        assert!(
            matches!(
                drv.borrow().recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ),
            "K02: Solicited(Z) empty reply must NOT close AwaitingPinnedHydration"
        );
        assert!(
            store.interaction_submission_state(&key_z).is_none(),
            "K02: archived Z lock must be cleared by its own solicited empty reply"
        );
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight),
            "K02: active C uncertain lock must remain InFlight"
        );
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-k02-z-c"),
            "K02: active C cache must remain intact"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-k02-z-c"),
            "K02: active C session tab must remain intact"
        );
        assert!(
            crate::theme::current_ui_preferences()
                .session_tabs
                .iter()
                .any(|k| k == "local:thr-k02-z-c"),
            "K02: active C persisted preference tab must remain intact"
        );

        // Real `[C]` arrives -> unlocks C to Failed, keeps cache/tab/prefs, enters Idle!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_c],
                },
            })],
            6,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(matches!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-k02-z-c")
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-k02-z-c")
        );
        assert!(
            crate::theme::current_ui_preferences()
                .session_tabs
                .iter()
                .any(|k| k == "local:thr-k02-z-c")
        );
    }

    // -------------------------------------------------------------------------
    // Sub-case 1b (K02): Two in-flight X queries + 1 [C] query (`[Recovery(X), Recovery(X), Recovery({C})]`)
    // produced organically via a 2nd `Lagged` + `DropAmbiguousAndRefetch`:
    // `[D]` -> 1st `[]` (confirms X, dispatches `[C]`) -> 2nd `[]` (from duplicate X, AFTER `[C]`
    // accepted!) MUST NOT evict active C -> `[C]` unlocks C cleanly and reaches Idle!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-k02b-p0", HarnessKind::Codex);
        let mut thr_c = make_thread("thr-k02b-z-c", HarnessKind::Codex);
        thr_c.pending_interactions.push(PendingInteractionRef {
            id: "ia-k02b-c".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Active C approval B".to_owned(),
        });
        let thr_d = make_thread("thr-k02b-z-d", HarnessKind::Codex);

        let mut prefs = UiPreferences::default();
        for idx in 1..=256usize {
            prefs
                .pinned_threads
                .insert(format!("local:thr-k02b-a-{idx:03}"));
        }
        prefs.pinned_threads.insert("local:thr-k02b-z-d".to_owned());
        prefs.session_tabs.push("local:thr-k02b-z-c".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_c.clone());
        model.threads.push(thr_d.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        *store.command_sink.borrow_mut() = Some(Rc::new(move |_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02b-z-c".to_owned(),
            interaction_id: "ia-k02b-c".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02b-z-c".to_owned(),
                interaction_id: "ia-k02b-c".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );

        // Lagged #1 -> InitialStateLoaded -> R0(X) accepted.
        let lag1 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag1.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init1 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0.clone()])),
            })],
            2,
        );
        for rcmd in init1.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // Lagged #2 while R0(X) is in flight -> `on_initial_state_loaded` resets
        // `stale_hydrate_to_drain = 0` (Core synchronous FIFO already drained gen-1 R0(X)).
        let lag2 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 3 }],
            3,
        );
        for rcmd in lag2.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init2 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            4,
        );
        assert_eq!(init2.recovery_commands.len(), 1);
        for rcmd in init2.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // Seed a 2nd in-flight gen-2 `Recovery(X)` batch so the accepted FIFO queue contains
        // `[Recovery(X), Recovery(X)]` ahead of `[D]`, 1st `[]`, `[C]` acceptance, and 2nd `[]`!
        let gen2 = drv.borrow().recovery.current_generation();
        let x_set: std::collections::BTreeSet<String> = (1..=256usize)
            .map(|idx| format!("thr-k02b-a-{idx:03}"))
            .collect();
        drv.borrow_mut()
            .recovery
            .push_accepted_recovery_hydrate_batch_for_test(gen2, x_set);

        // Delegated `[D]` arrives before the two X empties!
        let out_d = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_d],
                },
            })],
            6,
        );
        assert!(out_d.recovery_commands.is_empty());

        // 1st X empty reply -> confirms X absent, emits R3([C]); accept R3([C])!
        // Accepted FIFO queue is now `[Recovery(X), Recovery({C})]`!
        let out_x1 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 7,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            7,
        );
        assert_eq!(out_x1.recovery_commands.len(), 1);
        for rcmd in out_x1.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // 2nd X empty reply (AFTER R3([C]) was accepted!): MUST bind to the 2nd `Recovery(X)`
        // and NEVER touch active C's cache, session tab, persisted prefs, or approval lock!
        let out_x2 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 8,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            8,
        );
        assert!(out_x2.recovery_commands.is_empty());
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ));
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight),
            "K02: 2nd empty reply for duplicate X batch must NOT clear active C lock"
        );
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-k02b-z-c"),
            "K02: 2nd empty reply for duplicate X batch must NOT evict active C cache"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-k02b-z-c"),
            "K02: 2nd empty reply for duplicate X batch must NOT prune active C tab"
        );
        assert!(
            crate::theme::current_ui_preferences()
                .session_tabs
                .iter()
                .any(|k| k == "local:thr-k02b-z-c"),
            "K02: 2nd empty reply for duplicate X batch must NOT prune persisted C tab"
        );

        // Real `[C]` arrives -> unlocks C to Failed, enters Idle!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 9,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_c],
                },
            })],
            9,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(matches!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::Failed(_))
        ));
    }

    // -------------------------------------------------------------------------
    // Sub-case 1c (Cross-stage Gap A): During `AwaitingInitialState` AFTER `LoadInitialState` is
    // accepted by Core and BEFORE `InitialStateLoaded` arrives, `dispatch_solicited_interaction_reconcile(Z_archived)`
    // is accepted -> `InitialStateLoaded` preserves `Solicited(Z)` ahead of `Recovery([C])` ->
    // `Z`'s empty reply `[]` arrives FIRST -> clears `Z` ONLY while active `C`'s cache, tab,
    // persisted prefs, and uncertain lock stay 100% intact -> `[C]` completes recovery cleanly!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-k02c-p0", HarnessKind::Codex);
        let mut thr_c = make_thread("thr-k02c-c", HarnessKind::Codex);
        thr_c.pending_interactions.push(PendingInteractionRef {
            id: "ia-k02c-c".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Active C approval".to_owned(),
        });

        let mut prefs = UiPreferences::default();
        prefs.session_tabs.push("local:thr-k02c-c".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_c.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        *store.command_sink.borrow_mut() = Some(Rc::new(move |_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02c-c".to_owned(),
            interaction_id: "ia-k02c-c".to_owned(),
        };
        let key_z = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02c-z-arch".to_owned(),
            interaction_id: "ia-k02c-z".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02c-c".to_owned(),
                interaction_id: "ia-k02c-c".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );

        // Lagged -> accept `LoadInitialState` (`AwaitingInitialState` + `Accepted`).
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingInitialState { .. }
        ));

        // BEFORE `InitialStateLoaded` arrives, submit `Z_archived` and trigger solicited reconcile!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02c-z-arch".to_owned(),
                interaction_id: "ia-k02c-z".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let ticket_z = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_z,
            vec!["thr-k02c-z-arch".to_owned()],
            Vec::new(),
        );

        // `InitialStateLoaded` arrives -> MUST preserve `Solicited(Z)` ahead of `Recovery([C])`!
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // `Z_archived`'s empty reply `[]` arrives FIRST (in Core FIFO order ahead of `[C]`):
        // MUST settle `Z` ONLY and keep active `C`'s cache, tab, persisted prefs, and lock intact!
        let out_z = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            3,
        );
        assert!(out_z.recovery_commands.is_empty());
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ));
        assert!(
            store.interaction_submission_state(&key_z).is_none(),
            "K02(Gap A): archived Z lock must clear on its own empty reply"
        );
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight),
            "K02(Gap A): active C uncertain lock must remain InFlight"
        );
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-k02c-c"),
            "K02(Gap A): active C cache must remain intact"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-k02c-c"),
            "K02(Gap A): active C session tab must remain intact"
        );
        assert!(
            crate::theme::current_ui_preferences()
                .session_tabs
                .iter()
                .any(|k| k == "local:thr-k02c-c"),
            "K02(Gap A): active C persisted preference tab must remain intact"
        );

        // Real `[C]` arrives -> unlocks C to Failed, keeps cache/tab/prefs, enters Idle!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_c],
                },
            })],
            4,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(matches!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
    }

    // -------------------------------------------------------------------------
    // Sub-case 1d (Cross-stage Gap B): During `AwaitingPinnedHydration`, `Solicited(Z_archived)`
    // is accepted AFTER `Recovery([C])` while recovery also has an active remote thread reload ->
    // `[C]` finishes `AwaitingPinnedHydration` and transitions to `AwaitingActiveThreadReload` ->
    // `Z_archived`'s empty reply `[]` arrives DURING `AwaitingActiveThreadReload` -> MUST settle
    // `Z` immediately AND leave 0 leaked permits when recovery later completes to `Idle`!
    // -------------------------------------------------------------------------
    {
        use workbench_core::model::{ActiveRemoteThreadState, TranscriptPage};
        use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

        let peer = PairedPeerRecord {
            host_id: "peer-k02d".to_owned(),
            display_name: "Peer K02D".to_owned(),
            cert_sha256: "fp-k02d".to_owned(),
            endpoints: Vec::new(),
            relay_url: None,
            paired_at_ms: 1,
            revoked: false,
            updated_at_ms: 1,
        };
        let rem_summary = RemoteThreadSummary {
            host_id: "peer-k02d".to_owned(),
            shared_workspace_id: "sw-k02d".to_owned(),
            thread_id: "thr-k02d-rem".to_owned(),
            title: "Remote K02D".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1,
            total_transcript_items: 1,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let empty_page = TranscriptPage {
            thread_id: "thr-k02d-rem".to_owned(),
            items: Vec::new(),
            total_items: 0,
            earliest_seq: None,
            latest_seq: None,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };

        let thr_p0 = make_thread("thr-k02d-p0", HarnessKind::Codex);
        let thr_c = make_thread("thr-k02d-c", HarnessKind::Codex);

        let mut prefs = UiPreferences::default();
        prefs.session_tabs.push("local:thr-k02d-c".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.paired_peers.push(peer.clone());
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_c.clone());
        model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
            "peer-k02d".to_owned(),
            "Peer K02D".to_owned(),
            rem_summary.clone(),
            empty_page.clone(),
            1,
        ));

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        *store.command_sink.borrow_mut() = Some(Rc::new(move |_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_z = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-k02d-z-arch".to_owned(),
            interaction_id: "ia-k02d-z".to_owned(),
        };

        // Lagged -> LoadInitialState accepted -> InitialStateLoaded (preserving paired peer) ->
        // enters `AwaitingPinnedHydration` with `Recovery([C])` accepted!
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let mut snap = make_snap(vec![thr_p0]);
        snap.paired_peers.push(peer);
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(snap),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // Now accept `Solicited(Z_archived)` AFTER `Recovery([C])` -> FIFO is `[Recovery({C}), Solicited(Z)]`!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-k02d-z-arch".to_owned(),
                interaction_id: "ia-k02d-z".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let ticket_z = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_z,
            vec!["thr-k02d-z-arch".to_owned()],
            Vec::new(),
        );
        assert_eq!(
            store.interaction_submission_state(&key_z),
            Some(SharedSubmissionState::InFlight)
        );

        // `[C]` arrives -> completes `AwaitingPinnedHydration`, transitions to
        // `AwaitingActiveThreadReload` (remote), and preserves `Solicited(Z)`!
        let out_c = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_c],
                },
            })],
            3,
        );
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingActiveThreadReload { .. }
        ));
        assert_eq!(out_c.recovery_commands.len(), 1);
        for rcmd in out_c.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1),
            "K02(Gap B): Solicited(Z) must remain tracked across transition to AwaitingActiveThreadReload"
        );

        // `Z_archived`'s empty reply `[]` arrives DURING `AwaitingActiveThreadReload`:
        // MUST immediately settle `Z` and drain BOTH queues (0 leaked permits)!
        let out_z = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            4,
        );
        assert!(out_z.recovery_commands.is_empty());
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingActiveThreadReload { .. }
        ));
        assert!(
            store.interaction_submission_state(&key_z).is_none(),
            "K02(Gap B): Solicited(Z) empty reply during AwaitingActiveThreadReload must settle Z immediately"
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0),
            "K02(Gap B): zero dead permits may leak into Idle"
        );

        // Active remote thread reload completes -> `Idle` cleanly!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-k02d".to_owned(),
                    thread: rem_summary,
                    snapshot: empty_page,
                    pending_interactions: Vec::new(),
                    subscription_id: 2,
                },
            })],
            5,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
        assert!(matches!(
            drv.borrow_mut()
                .recovery
                .classify_incoming_event(&CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                }),
            crate::bridge::recovery::RecoveryEventDisposition::DropStale
        ));
    }

    // -------------------------------------------------------------------------
    // Sub-case 2 (L12): 18 off-page targets; feeding 17 single-target partial non-empty summaries
    // hits `MAX_PARTIAL_HYDRATE_REFETCHES = 16` on the 17th frame -> conservative `unconfirmed_exit`
    // transitions cleanly to `Idle` while keeping the 18th target's cache, tab, persisted prefs,
    // and uncertain approval lock 100% intact!
    // -------------------------------------------------------------------------
    {
        let thr_p0 = make_thread("thr-l12-p0", HarnessKind::Codex);
        let mut prefs = UiPreferences::default();
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        let mut off_threads = Vec::new();
        for idx in 1..=18usize {
            let tid = format!("thr-l12-{idx:02}");
            let mut t = make_thread(&tid, HarnessKind::Codex);
            if idx == 18 {
                t.pending_interactions.push(PendingInteractionRef {
                    id: "ia-l12-18".to_owned(),
                    kind: PendingInteractionKind::Approval,
                    summary: "18th target uncertain approval".to_owned(),
                });
                prefs.session_tabs.push(format!("local:{tid}"));
            } else {
                prefs.pinned_threads.insert(format!("local:{tid}"));
            }
            model.threads.push(t.clone());
            off_threads.push(t);
        }
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        *store.command_sink.borrow_mut() = Some(Rc::new(move |_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_18 = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-l12-18".to_owned(),
            interaction_id: "ia-l12-18".to_owned(),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-l12-18".to_owned(),
                interaction_id: "ia-l12-18".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }

        // First 16 partial replies keep refetches open (`MAX_PARTIAL_HYDRATE_REFETCHES == 16`).
        let mut next_seq = 3u64;
        for idx in 0..MAX_PARTIAL_HYDRATE_REFETCHES {
            let out = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![off_threads[idx].clone()],
                    },
                })],
                next_seq,
            );
            next_seq += 1;
            assert!(matches!(
                drv.borrow().recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ));
            for rcmd in out.recovery_commands {
                let _ = dispatch_recovery_command(&store, rcmd);
            }
        }

        // 17th partial reply triggers conservative `unconfirmed_exit` -> exits to `Idle` cleanly
        // without hanging, while preserving the 18th unconfirmed target's cache, tab, prefs & lock!
        let out_17 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: next_seq,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![off_threads[16].clone()],
                },
            })],
            next_seq,
        );
        assert!(out_17.recovery_commands.is_empty());
        assert_eq!(
            drv.borrow().recovery.stage,
            RecoveryStage::Idle,
            "L12: 17th partial reply must exit AwaitingPinnedHydration conservatively to Idle"
        );
        assert!(!*store.pending_initial_hydration.borrow());
        assert!(
            store
                .model
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-l12-18"),
            "L12: unconfirmed 18th target cache must remain intact"
        );
        assert!(
            store
                .session_tabs
                .borrow()
                .tabs
                .iter()
                .any(|k| k == "local:thr-l12-18"),
            "L12: unconfirmed 18th target session tab must remain intact"
        );
        assert!(
            crate::theme::current_ui_preferences()
                .session_tabs
                .iter()
                .any(|k| k == "local:thr-l12-18"),
            "L12: unconfirmed 18th target persisted preference tab must remain intact"
        );
        assert_eq!(
            store.interaction_submission_state(&key_18),
            Some(SharedSubmissionState::InFlight),
            "L12: unconfirmed 18th target uncertain approval lock must remain InFlight"
        );
    }
}

#[test]
fn k03_k04_real_209_observer_exact_id_retirement_and_manual_release_slow_write_protection() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_recovery_command, handle_intent, request_manual_interaction_reconcile,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::contracts::{ApprovalDecision, QuestionSubmission};
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-k34".to_owned(),
        display_name: "Peer K34".to_owned(),
        cert_sha256: "fp-k34".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-k34".to_owned(),
        shared_workspace_id: "sw-k34".to_owned(),
        thread_id: "thr-k34".to_owned(),
        title: "远端 K03/K04".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 3,
    };
    let empty_page = TranscriptPage {
        thread_id: "thr-k34".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let item_a = PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval A".to_owned(),
    };
    let item_q = PendingInteractionRef {
        id: "ia-q".to_owned(),
        kind: PendingInteractionKind::Question,
        summary: "Question Q".to_owned(),
    };
    let item_r = PendingInteractionRef {
        id: "ia-r".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval R".to_owned(),
    };
    let make_snap = || InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads: Vec::new(),
            results: Vec::new(),
            total_matches: 0,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: vec![peer.clone()],
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };
    let key_a = SharedInteractionKey {
        host_id: Some("peer-k34".to_owned()),
        shared_workspace_id: Some("sw-k34".to_owned()),
        thread_id: "thr-k34".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-k34".to_owned()),
        shared_workspace_id: Some("sw-k34".to_owned()),
        thread_id: "thr-k34".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };
    let key_r = SharedInteractionKey {
        host_id: Some("peer-k34".to_owned()),
        shared_workspace_id: Some("sw-k34".to_owned()),
        thread_id: "thr-k34".to_owned(),
        interaction_id: "ia-r".to_owned(),
    };
    let card_key_q = InteractionSubmissionKey {
        host_id: Some("peer-k34".to_owned()),
        shared_workspace_id: Some("sw-k34".to_owned()),
        thread_id: "thr-k34".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };

    // Helper mounting REAL `wo-209-cards` observer (`super::install(&cx)`) + PumpDriver!
    let make_mounted_fixture = || {
        let mut model = WorkbenchStore::empty_state();
        model.paired_peers.push(peer.clone());
        model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
            "peer-k34".to_owned(),
            "Peer K34".to_owned(),
            rem_summary.clone(),
            empty_page.clone(),
            vec![item_a.clone(), item_q.clone(), item_r.clone()],
            1,
        ));
        let store = Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&store.event_observers),
            Rc::clone(&store.intent_handlers),
            store.preflight_review.borrow().clone(),
            Rc::clone(&store.settings_close_interceptors),
            Rc::clone(&store.focus_consumers),
        ));
        let ui_emit = Rc::clone(&store);
        let cx = FeatureCtx {
            store: Rc::clone(&store),
            emit: Rc::new(move |intent| {
                handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install(&cx);
        let domain = card_domain_store(&store);
        let sent_writes = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let sw_c = Rc::clone(&sent_writes);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::ResolveRemoteInteraction { interaction_id, .. } = cmd {
                    sw_c.borrow_mut().push(interaction_id);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        // Submit A (accepted), Q (serialized), R (serialized).
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-k34".to_owned()),
                shared_workspace_id: Some("sw-k34".to_owned()),
                thread_id: "thr-k34".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert!(domain.begin_submission(card_key_q.clone(), SubmissionKind::Question));
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-k34".to_owned()),
                shared_workspace_id: Some("sw-k34".to_owned()),
                thread_id: "thr-k34".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["yes".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-k34".to_owned()),
                shared_workspace_id: Some("sw-k34".to_owned()),
                thread_id: "thr-k34".to_owned(),
                interaction_id: "ia-r".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);

        // Lagged + InitialStateLoaded + reopen snapshot `[Q, R]` (clears A -> records `"ia-a"`,
        // promotes Q!).
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-k34".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_q.clone(), item_r.clone()],
                    subscription_id: 10,
                },
            })],
            3,
        );
        assert!(store.interaction_submission_state(&key_a).is_none());
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned()]
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&("peer-k34".to_owned(), "thr-k34".to_owned()))
                .map(|q| q.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()),
            Some(vec!["ia-a".to_owned()])
        );
        (store, domain, drv, sent_writes)
    };

    // -------------------------------------------------------------------------
    // K03 Part A: With REAL 209 mounted, Q succeeds ONCE -> reducer + wo-209-cards observer run ->
    // `"ia-a"` MUST remain in `unobserved_remote_rpc_ids`, R promotes -> A's late Error MUST NOT
    // fail R -> verify BOTH R real success AND R real failure on live connection!
    // -------------------------------------------------------------------------
    for r_succeeds in [true, false] {
        let (store, domain, drv, sent_writes) = make_mounted_fixture();
        // Q succeeds ONCE (crosses reducer + real `wo-209-cards` observer!).
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-k34".to_owned(),
                    thread_id: "thr-k34".to_owned(),
                    interaction_id: "ia-q".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Submitted {
                        selected_options: vec!["yes".to_owned()],
                        free_text: None,
                    }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_r.clone()],
                },
            })],
            4,
        );
        assert!(store.interaction_submission_state(&key_q).is_none());
        assert_eq!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&("peer-k34".to_owned(), "thr-k34".to_owned()))
                .map(|q| q.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()),
            Some(vec!["ia-a".to_owned()]),
            "K03: Q's single success through reducer + 209 observer MUST NOT consume A's protection!"
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()]
        );
        assert_eq!(
            store.interaction_submission_state(&key_r),
            Some(SharedSubmissionState::InFlight)
        );
        // Verify real `wo-209-cards` observer settled card-local Q state (`Submitting -> Settled`)
        // without touching parent `UiStore`'s `unobserved_remote_rpc_ids`.
        assert_eq!(
            domain.submission_status(&card_key_q),
            SubmissionStatus::Settled,
            "K03: real wo-209-cards observer must transition card-local Q to Settled"
        );

        // A's late timeout Error arrives while R is in flight -> absorbed by `"ia-a"`, R stays InFlight!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                    message: "late A timeout".to_owned(),
                },
            })],
            5,
        );
        assert_eq!(
            store.interaction_submission_state(&key_r),
            Some(SharedSubmissionState::InFlight),
            "K03(r_succeeds={r_succeeds}): A's late error MUST NOT falsely fail in-flight R"
        );
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty()
        );

        // R's own terminal outcome on live connection!
        if r_succeeds {
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 6,
                    event: CoreEvent::RemoteInteractionResolved {
                        host_id: "peer-k34".to_owned(),
                        thread_id: "thr-k34".to_owned(),
                        interaction_id: "ia-r".to_owned(),
                        resolved: true,
                        already_resolved: false,
                        resolution: Some(InteractionResolution::Approved { note: None }),
                        state: ThreadRunState::Idle,
                        pending_interactions: Vec::new(),
                    },
                })],
                6,
            );
            assert!(store.interaction_submission_state(&key_r).is_none());
        } else {
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 6,
                    event: CoreEvent::Error {
                        operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                        message: "real R error".to_owned(),
                    },
                })],
                6,
            );
            assert!(matches!(
                store.interaction_submission_state(&key_r),
                Some(SharedSubmissionState::Failed(ref m)) if m.contains("real R error")
            ));
        }
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()]
        );
    }

    // -------------------------------------------------------------------------
    // K03 Part B (reverse verification): Late `RemoteInteractionResolved("ia-a")` retires ONLY
    // `"ia-a"` exactly once; subsequent real R error immediately unlocks R to Failed!
    // -------------------------------------------------------------------------
    {
        let (store, _domain, drv, sent_writes) = make_mounted_fixture();
        // Q succeeds -> R promoted, `"ia-a"` still protected.
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-k34".to_owned(),
                    thread_id: "thr-k34".to_owned(),
                    interaction_id: "ia-q".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Submitted {
                        selected_options: vec!["yes".to_owned()],
                        free_text: None,
                    }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_r.clone()],
                },
            })],
            4,
        );
        // Late `RemoteInteractionResolved("ia-a")` arrives -> retires exact `"ia-a"` once!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-k34".to_owned(),
                    thread_id: "thr-k34".to_owned(),
                    interaction_id: "ia-a".to_owned(),
                    resolved: true,
                    already_resolved: true,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_r.clone()],
                },
            })],
            5,
        );
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty(),
            "K03: late RemoteInteractionResolved(ia-a) must retire exact ia-a entry"
        );
        // Now R's real error immediately unlocks R to Failed!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                    message: "real R failure after A resolved".to_owned(),
                },
            })],
            6,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_r),
            Some(SharedSubmissionState::Failed(ref m)) if m.contains("real R failure")
        ));
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()]
        );
    }

    // -------------------------------------------------------------------------
    // K04 (`2 x 2 = 4` sub-paths, REAL 209 mounted, live connection throughout):
    // First ID-less Error belongs to A (`first_error_is_a == true`, so Q's real Error arrives
    // AFTER manual release of Q) OR belongs to Q (`first_error_is_a == false`, A's error was lost
    // in Lagged). In BOTH cases user manually refreshes Q before Q's terminal event -> Q unlocks
    // to Failed, `"ia-q"` is recorded in `unobserved_remote_rpc_ids`, R promotes -> verify BOTH
    // R success AND R failure with zero false unlock, zero deadlock, and zero auto-replay!
    // -------------------------------------------------------------------------
    for first_error_is_a in [true, false] {
        for r_succeeds in [true, false] {
            let (store, _domain, drv, sent_writes) = make_mounted_fixture();
            let q_tok = store
                .transient
                .borrow()
                .shared_interaction_attempt_tokens
                .get(&key_q)
                .copied();
            let r_tok = store
                .transient
                .borrow()
                .shared_interaction_attempt_tokens
                .get(&key_r)
                .copied();
            assert!(q_tok.is_some());
            assert!(r_tok.is_some());

            // 1st ID-less Error arrives -> absorbs `"ia-a"`, Q stays InFlight + uncertain!
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::Error {
                        operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                        message: if first_error_is_a {
                            "late A error".to_owned()
                        } else {
                            "real Q error".to_owned()
                        },
                    },
                })],
                4,
            );
            assert_eq!(
                store.interaction_submission_state(&key_q),
                Some(SharedSubmissionState::InFlight)
            );
            assert!(store.is_interaction_uncertain(&key_q));
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .shared_interaction_attempt_tokens
                    .get(&key_q)
                    .copied(),
                q_tok
            );

            // User manually refreshes Q while Q's RPC may still be flying -> snapshot `[Q, R]`
            // unlocks Q to Failed, records `"ia-q"` in `unobserved_remote_rpc_ids`, promotes R!
            assert!(request_manual_interaction_reconcile(&store, &key_q));
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-k34".to_owned(),
                        thread: rem_summary.clone(),
                        snapshot: empty_page.clone(),
                        pending_interactions: vec![item_q.clone(), item_r.clone()],
                        subscription_id: 11,
                    },
                })],
                5,
            );
            assert!(matches!(
                store.interaction_submission_state(&key_q),
                Some(SharedSubmissionState::Failed(_))
            ));
            assert!(
                store
                    .transient
                    .borrow()
                    .shared_interaction_attempt_tokens
                    .get(&key_q)
                    .is_none()
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .unobserved_remote_rpc_attempts
                    .get(&("peer-k34".to_owned(), "thr-k34".to_owned()))
                    .map(|q| q.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()),
                Some(vec!["ia-q".to_owned()]),
                "K04: manually releasing AbsorbedAmbiguousError Q must preserve ia-q slow-write protection"
            );
            assert_eq!(
                *sent_writes.borrow(),
                vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()]
            );
            assert_eq!(
                store.interaction_submission_state(&key_r),
                Some(SharedSubmissionState::InFlight)
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .shared_interaction_attempt_tokens
                    .get(&key_r)
                    .copied(),
                r_tok
            );

            let mut next_seq = 6u64;
            if first_error_is_a {
                // Q's real ID-less Error now arrives -> MUST be absorbed by `"ia-q"`, keeping R
                // strictly `InFlight` (NEVER falsely failed)!
                let _ = drv.borrow_mut().process_frames(
                    &store,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq,
                        event: CoreEvent::Error {
                            operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                            message: "late Q real error".to_owned(),
                        },
                    })],
                    next_seq,
                );
                next_seq += 1;
                assert_eq!(
                    store.interaction_submission_state(&key_r),
                    Some(SharedSubmissionState::InFlight),
                    "K04(alpha, r_succeeds={r_succeeds}): late Q error MUST NOT falsely unlock R"
                );
                assert_eq!(
                    store
                        .transient
                        .borrow()
                        .shared_interaction_attempt_tokens
                        .get(&key_r)
                        .copied(),
                    r_tok
                );
                assert!(
                    store
                        .transient
                        .borrow()
                        .unobserved_remote_rpc_attempts
                        .is_empty()
                );

                // Now R's own terminal outcome arrives!
                if r_succeeds {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq,
                            event: CoreEvent::RemoteInteractionResolved {
                                host_id: "peer-k34".to_owned(),
                                thread_id: "thr-k34".to_owned(),
                                interaction_id: "ia-r".to_owned(),
                                resolved: true,
                                already_resolved: false,
                                resolution: Some(InteractionResolution::Approved { note: None }),
                                state: ThreadRunState::Idle,
                                pending_interactions: vec![item_q.clone()],
                            },
                        })],
                        next_seq,
                    );
                    assert!(store.interaction_submission_state(&key_r).is_none());
                    assert!(
                        store
                            .transient
                            .borrow()
                            .shared_interaction_attempt_tokens
                            .get(&key_r)
                            .is_none()
                    );
                } else {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq,
                            event: CoreEvent::Error {
                                operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                                message: "real R error after Q error".to_owned(),
                            },
                        })],
                        next_seq,
                    );
                    assert!(matches!(
                        store.interaction_submission_state(&key_r),
                        Some(SharedSubmissionState::Failed(ref m)) if m.contains("real R error")
                    ));
                    assert!(
                        store
                            .transient
                            .borrow()
                            .shared_interaction_attempt_tokens
                            .get(&key_r)
                            .is_none()
                    );
                }
            } else {
                // Branch beta: 1st error was Q's own; no extra Q event arrives.
                if r_succeeds {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq,
                            event: CoreEvent::RemoteInteractionResolved {
                                host_id: "peer-k34".to_owned(),
                                thread_id: "thr-k34".to_owned(),
                                interaction_id: "ia-r".to_owned(),
                                resolved: true,
                                already_resolved: false,
                                resolution: Some(InteractionResolution::Approved { note: None }),
                                state: ThreadRunState::Idle,
                                pending_interactions: vec![item_q.clone()],
                            },
                        })],
                        next_seq,
                    );
                    assert!(store.interaction_submission_state(&key_r).is_none());
                    assert!(
                        store
                            .transient
                            .borrow()
                            .shared_interaction_attempt_tokens
                            .get(&key_r)
                            .is_none()
                    );
                } else {
                    // R's own Error consumes `"ia-q"`, keeping R conservatively `InFlight + uncertain`
                    // with `unsettled == 0`; manual refresh on R cleanly unlocks R (ZERO deadlock!).
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq,
                            event: CoreEvent::Error {
                                operation: "ResolveRemoteInteraction(peer-k34/thr-k34)".to_owned(),
                                message: "real R error beta".to_owned(),
                            },
                        })],
                        next_seq,
                    );
                    next_seq += 1;
                    assert_eq!(
                        store.interaction_submission_state(&key_r),
                        Some(SharedSubmissionState::InFlight)
                    );
                    assert!(store.is_interaction_uncertain(&key_r));
                    assert!(request_manual_interaction_reconcile(&store, &key_r));
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq,
                            event: CoreEvent::RemoteThreadOpened {
                                host_id: "peer-k34".to_owned(),
                                thread: rem_summary.clone(),
                                snapshot: empty_page.clone(),
                                pending_interactions: vec![item_q.clone(), item_r.clone()],
                                subscription_id: 12,
                            },
                        })],
                        next_seq,
                    );
                    assert!(
                        matches!(
                            store.interaction_submission_state(&key_r),
                            Some(SharedSubmissionState::Failed(_))
                        ),
                        "K04(beta, r_succeeds=false): manual refresh on R must cleanly unlock R with zero deadlock"
                    );
                    assert!(
                        store
                            .transient
                            .borrow()
                            .shared_interaction_attempt_tokens
                            .get(&key_r)
                            .is_none()
                    );
                }
            }
            // Strictly 1 send per interaction across all 4 K04 paths, ZERO auto-replays!
            assert_eq!(
                *sent_writes.borrow(),
                vec!["ia-a".to_owned(), "ia-q".to_owned(), "ia-r".to_owned()]
            );
        }
    }
}

#[test]
fn m02_n11_recovery_empty_or_error_never_steals_queued_solicited_permit_across_both_layers() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{
        dispatch_recovery_command, dispatch_solicited_interaction_reconcile, handle_intent,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::{MAX_CORE_HYDRATE_ROOT_BATCH, RecoveryStage};
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    for first_frame_is_error in [false, true] {
        let thr_p0 = make_thread("thr-m02-p0", HarnessKind::Codex);
        let mut thr_z_stale = make_thread("thr-m02-z-257", HarnessKind::Codex);
        thr_z_stale
            .pending_interactions
            .push(PendingInteractionRef {
                id: "ia-m02-z".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "Stale Z pending approval".to_owned(),
            });
        let thr_z_resolved = make_thread("thr-m02-z-257", HarnessKind::Codex);

        let mut prefs = UiPreferences::default();
        for idx in 1..=256usize {
            prefs
                .pinned_threads
                .insert(format!("local:thr-m02-a-{idx:03}"));
        }
        prefs.session_tabs.push("local:thr-m02-z-257".to_owned());
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_z_stale.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_writes: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let w_c = Rc::clone(&sent_writes);
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                match cmd {
                    UiCommand::ResolveApproval { interaction_id, .. } => {
                        w_c.borrow_mut().push(interaction_id);
                    }
                    UiCommand::HydratePinnedThreads { thread_ids } => {
                        h_c.borrow_mut().push(thread_ids);
                    }
                    _ => {}
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_z = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m02-z-257".to_owned(),
            interaction_id: "ia-m02-z".to_owned(),
        };
        // Z is accepted BEFORE Lagged -> holds a post-Lagged uncertain lock with stale pending cache!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-m02-z-257".to_owned(),
                interaction_id: "ia-m02-z".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert_eq!(*sent_writes.borrow(), vec!["ia-m02-z".to_owned()]);

        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        assert_eq!(init.recovery_commands.len(), 1);
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(sent_hydrates.borrow()[0].len(), MAX_CORE_HYDRATE_ROOT_BATCH);

        // User manually triggers reconcile S(Z) while R(X_256) is in flight!
        let ticket_z = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_z,
            vec!["thr-m02-z-257".to_owned()],
            Vec::new(),
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1)
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .len(),
            1
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_tickets
                .len(),
            1
        );

        if !first_frame_is_error {
            // M02: 1st empty reply belongs strictly to R(X_256). MUST NOT steal S(Z) from UiStore
            // and MUST keep Z strictly `InFlight` (cannot resubmit from stale cache)!
            let out_r0 = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: Vec::new(),
                    },
                })],
                3,
            );
            assert!(matches!(
                drv.borrow().recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ));
            assert_eq!(
                drv.borrow()
                    .recovery
                    .pending_solicited_hydrate_counts_for_test(),
                (1, 1),
                "M02: RecoveryCoordinator must preserve S(Z) after R(X) empty reply"
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_permits
                    .len(),
                1,
                "M02: UiStore must preserve S(Z) permit after R(X) empty reply"
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_tickets
                    .len(),
                1
            );
            assert_eq!(
                store.interaction_submission_state(&key_z),
                Some(SharedSubmissionState::InFlight),
                "M02: Z MUST remain InFlight (never unlocked to Failed from stale cache!)"
            );
            // Attempting resubmit on Z must be rejected while Z is still InFlight!
            handle_intent(
                &store,
                UiIntent::ResolveApproval(ApprovalDecision {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-m02-z-257".to_owned(),
                    interaction_id: "ia-m02-z".to_owned(),
                    approved: true,
                    for_session: false,
                    note: None,
                }),
            );
            assert_eq!(
                *sent_writes.borrow(),
                vec!["ia-m02-z".to_owned()],
                "M02: Z resubmit must remain blocked until Z's own fresh snapshot arrives"
            );

            assert_eq!(out_r0.recovery_commands.len(), 1);
            for rcmd in out_r0.recovery_commands {
                let _ = dispatch_recovery_command(&store, rcmd);
            }

            // Now S(Z)'s own fresh reply `[thr_z_resolved]` arrives -> settles Z and clears S(Z)
            // in BOTH layers while keeping R2([Z]) alive!
            let out_sz = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![thr_z_resolved.clone()],
                    },
                })],
                4,
            );
            assert!(out_sz.recovery_commands.is_empty());
            assert!(
                store.interaction_submission_state(&key_z).is_none(),
                "M02: fresh [Z] from S(Z) must clear already-resolved Z lock"
            );
            assert_eq!(
                drv.borrow()
                    .recovery
                    .pending_solicited_hydrate_counts_for_test(),
                (0, 0)
            );
            assert!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_permits
                    .is_empty()
            );
            assert!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_tickets
                    .is_empty()
            );

            // R2([Z])'s reply arrives -> finishes recovery cleanly to Idle!
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![thr_z_resolved],
                    },
                })],
                5,
            );
            assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        } else {
            // N11: 1st frame is `Error("HydratePinnedThreads")` belonging strictly to front R(X_256):
            // aborts recovery to Idle, MUST preserve S(Z) in BOTH RecoveryCoordinator AND UiStore,
            // and keep Z InFlight until S(Z)'s own reply arrives!
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::Error {
                        operation: "HydratePinnedThreads".to_owned(),
                        message: "recovery R(X) db busy".to_owned(),
                    },
                })],
                3,
            );
            assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
            assert_eq!(
                drv.borrow()
                    .recovery
                    .pending_solicited_hydrate_counts_for_test(),
                (1, 1),
                "N11: R(X) error must preserve S(Z) in RecoveryCoordinator"
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_permits
                    .len(),
                1,
                "N11: R(X) error must preserve S(Z) permit in UiStore"
            );
            assert_eq!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_tickets
                    .len(),
                1
            );
            assert_eq!(
                store.interaction_submission_state(&key_z),
                Some(SharedSubmissionState::InFlight)
            );

            // S(Z)'s own reply arrives in Idle -> settles Z and drops BOTH layers to (0, 0)!
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![thr_z_resolved],
                    },
                })],
                4,
            );
            assert!(store.interaction_submission_state(&key_z).is_none());
            assert_eq!(
                drv.borrow()
                    .recovery
                    .pending_solicited_hydrate_counts_for_test(),
                (0, 0)
            );
            assert!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_permits
                    .is_empty()
            );
            assert!(
                store
                    .transient
                    .borrow()
                    .accepted_solicited_hydrate_tickets
                    .is_empty()
            );
        }
    }
}

#[test]
fn m03_overlapping_recovery_and_solicited_hydrate_consume_strictly_one_batch_per_reply() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        InitialStoreSnapshot, PendingInteractionKind, PendingInteractionRef, ThreadSearchPage,
    };

    use crate::bridge::dispatch::{
        dispatch_recovery_command, dispatch_solicited_interaction_reconcile, handle_intent,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::bridge::recovery::RecoveryStage;
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_snap = |threads: Vec<ThreadSummary>| InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads,
            results: Vec::new(),
            total_matches: 1,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };

    let build_fixture = |prefix: &str| {
        let tid_a = format!("{prefix}-a");
        let tid_b = format!("{prefix}-b");
        let thr_p0 = make_thread(&format!("{prefix}-p0"), HarnessKind::Codex);
        let mut thr_a_pending = make_thread(&tid_a, HarnessKind::Codex);
        thr_a_pending
            .pending_interactions
            .push(PendingInteractionRef {
                id: format!("ia-{prefix}-a"),
                kind: PendingInteractionKind::Approval,
                summary: "Pending A".to_owned(),
            });
        let mut thr_b_pending = make_thread(&tid_b, HarnessKind::Codex);
        thr_b_pending
            .pending_interactions
            .push(PendingInteractionRef {
                id: format!("ia-{prefix}-b"),
                kind: PendingInteractionKind::Approval,
                summary: "Pending B".to_owned(),
            });
        let thr_b_resolved = make_thread(&tid_b, HarnessKind::Codex);

        let mut prefs = UiPreferences::default();
        prefs.pinned_threads.insert(format!("local:{tid_a}"));
        prefs.pinned_threads.insert(format!("local:{tid_b}"));
        crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_p0.clone());
        model.threads.push(thr_a_pending.clone());
        model.threads.push(thr_b_pending.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            prefs,
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_a = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: tid_a.clone(),
            interaction_id: format!("ia-{prefix}-a"),
        };
        let key_b = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: tid_b.clone(),
            interaction_id: format!("ia-{prefix}-b"),
        };
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: tid_a,
                interaction_id: key_a.interaction_id.clone(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: tid_b,
                interaction_id: key_b.interaction_id.clone(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        (
            store,
            drv,
            sent_hydrates,
            thr_p0,
            thr_a_pending,
            thr_b_pending,
            thr_b_resolved,
            key_a,
            key_b,
        )
    };

    // 1. Order 1: R(A, B) -> S(A) -> [A, B] -> [A], testing BOTH B resolved AND B still pending!
    for b_resolved in [true, false] {
        let (store, drv, sent_hydrates, thr_p0, thr_a, thr_b_pending, thr_b_resolved, key_a, key_b) =
            build_fixture(if b_resolved { "m03-r" } else { "m03-p" });
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let ticket_a = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_a,
            vec![key_a.thread_id.clone()],
            Vec::new(),
        );
        assert_eq!(sent_hydrates.borrow().len(), 2);

        // Frame 1: R(A, B)'s reply `[A, B]` arrives -> MUST consume ONLY R(A, B), settle BOTH A
        // and B via recovery lag_ticket, and keep S(A) intact in BOTH layers!
        let b_reply = if b_resolved {
            thr_b_resolved
        } else {
            thr_b_pending
        };
        let out_1 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone(), b_reply],
                },
            })],
            3,
        );
        assert!(out_1.recovery_commands.is_empty());
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        if b_resolved {
            assert!(
                store.interaction_submission_state(&key_b).is_none(),
                "M03(b_resolved=true): B lock must be cleared by R(A,B) on frame 1"
            );
        } else {
            assert!(
                matches!(
                    store.interaction_submission_state(&key_b),
                    Some(SharedSubmissionState::Failed(_))
                ),
                "M03(b_resolved=false): still-pending B must unlock to Failed on frame 1"
            );
        }
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1),
            "M03: trailing S(A) must remain intact in RecoveryCoordinator after R(A,B) reply"
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .len(),
            1,
            "M03: trailing S(A) must remain intact in UiStore after R(A,B) reply"
        );

        // Frame 2: S(A)'s real `[A]` arrives in Idle -> consumes S(A), both layers (0, 0)!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a],
                },
            })],
            4,
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty()
        );
        assert_eq!(sent_hydrates.borrow().len(), 2);
    }

    // 2. Reverse order: S(A) accepted after LoadInitialState -> InitialStateLoaded -> R(A, B) ->
    //    [A] (consumes S(A) only, 0 duplicate R!) -> [A, B] (settles B, reaches Idle!).
    {
        let (
            store,
            drv,
            sent_hydrates,
            thr_p0,
            thr_a,
            _thr_b_pending,
            thr_b_resolved,
            key_a,
            key_b,
        ) = build_fixture("m03-rev");
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let ticket_a = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_a,
            vec![key_a.thread_id.clone()],
            Vec::new(),
        );
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(sent_hydrates.borrow().len(), 2);

        // Frame 1: `[A]` settles S(A) ONLY; B stays InFlight and 0 duplicate recovery chunks emit!
        let out_1 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone()],
                },
            })],
            3,
        );
        assert!(
            out_1.recovery_commands.is_empty(),
            "M03(reverse): S(A) reply must NOT emit duplicate R(A,B)"
        );
        assert!(matches!(
            drv.borrow().recovery.stage,
            RecoveryStage::AwaitingPinnedHydration { .. }
        ));
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            store.interaction_submission_state(&key_b),
            Some(SharedSubmissionState::InFlight)
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty()
        );

        // Frame 2: `[A, B]` settles B and finishes recovery cleanly!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a, thr_b_resolved],
                },
            })],
            4,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(store.interaction_submission_state(&key_b).is_none());
        assert_eq!(sent_hydrates.borrow().len(), 2);
    }

    // 3. Bypass delegation summary `[A]` inserted ahead of `[A, B]` and `[A]` while `[R(A,B), S(A)]`
    //    are in flight -> `ambiguous_single_popped_batches` absorbs `[A, B]` without touching S(A)!
    {
        let (
            store,
            drv,
            _sent_hydrates,
            thr_p0,
            thr_a,
            _thr_b_pending,
            thr_b_resolved,
            key_a,
            key_b,
        ) = build_fixture("m03-del");
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap(vec![thr_p0])),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let ticket_a = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_a,
            vec![key_a.thread_id.clone()],
            Vec::new(),
        );

        // Bypass `[A]` arrives first -> pops R(A,B) into ambiguous history, refetches R(B), keeps S(A)!
        let out_bypass = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone()],
                },
            })],
            3,
        );
        for rcmd in out_bypass.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1),
            "M03(delegated): S(A) must survive bypass [A]"
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .len(),
            1
        );

        // Real `[A, B]` arrives -> absorbed by ambiguous R(A,B) WITHOUT consuming S(A), settles B!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a.clone(), thr_b_resolved],
                },
            })],
            4,
        );
        assert_eq!(drv.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(store.interaction_submission_state(&key_b).is_none());
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1),
            "M03(delegated): S(A) must still be intact for its own [A] reply"
        );

        // Real `[A]` from S(A) arrives -> drains S(A) cleanly to (0, 0)!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a],
                },
            })],
            5,
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty()
        );
    }
}

#[test]
fn m04_solicited_multi_root_partial_hit_settles_without_leaving_remnant_permits() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{PendingInteractionKind, PendingInteractionRef};

    use crate::bridge::dispatch::{dispatch_solicited_interaction_reconcile, handle_intent};
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::contracts::ApprovalDecision;
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    // -------------------------------------------------------------------------
    // Part 1: S(A, B, C) (A, B active; C archived and absent from model) receives its sole real
    // reply `[A, B]` (`len == 2`) -> MUST settle A, B AND clear C's lock while exiting BOTH layers
    // completely (0 residual `{C}` permits!), then test independent S(D) -> `[]` AND S(D) -> Error!
    // -------------------------------------------------------------------------
    for d_is_error in [false, true] {
        let mut thr_a = make_thread("thr-m04-a", HarnessKind::Codex);
        thr_a.pending_interactions.push(PendingInteractionRef {
            id: "ia-m04-a".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Pending A".to_owned(),
        });
        let thr_b_resolved = make_thread("thr-m04-b", HarnessKind::Codex);

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_a.clone());
        model.threads.push(thr_b_resolved.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_a = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-a".to_owned(),
            interaction_id: "ia-m04-a".to_owned(),
        };
        let key_b = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-b".to_owned(),
            interaction_id: "ia-m04-b".to_owned(),
        };
        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-c-arch".to_owned(),
            interaction_id: "ia-m04-c".to_owned(),
        };
        let key_d = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-d-arch".to_owned(),
            interaction_id: "ia-m04-d".to_owned(),
        };
        for k in [&key_a, &key_b, &key_c] {
            handle_intent(
                &store,
                UiIntent::ResolveApproval(ApprovalDecision {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: k.thread_id.clone(),
                    interaction_id: k.interaction_id.clone(),
                    approved: true,
                    for_session: false,
                    note: None,
                }),
            );
        }
        let _ = store.mark_accepted_interactions_uncertain();

        let ticket_abc = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_abc,
            vec![
                "thr-m04-a".to_owned(),
                "thr-m04-b".to_owned(),
                "thr-m04-c-arch".to_owned(),
            ],
            Vec::new(),
        );
        assert_eq!(sent_hydrates.borrow().len(), 1);
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (1, 1)
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .len(),
            1
        );

        // Sole real reply `[A, B]` arrives -> settles A (Failed), B (cleared), C (absent cleared),
        // and leaves (0, 0) residual permits in BOTH layers!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a, thr_b_resolved],
                },
            })],
            1,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert!(store.interaction_submission_state(&key_b).is_none());
        assert!(
            store.interaction_submission_state(&key_c).is_none(),
            "M04: archived C lock must be cleared when S(A,B,C) completes with [A,B]"
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0),
            "M04: completed S(A,B,C) must leave 0 residual permits in RecoveryCoordinator"
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty(),
            "M04: completed S(A,B,C) must leave 0 residual permits in UiStore"
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_tickets
                .is_empty()
        );

        // Now submit independent S(D) and verify BOTH `[]` AND `Error("HydratePinnedThreads")`!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: None,
                shared_workspace_id: None,
                thread_id: key_d.thread_id.clone(),
                interaction_id: key_d.interaction_id.clone(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let _ = store.mark_accepted_interactions_uncertain();
        let ticket_d = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_d,
            vec![key_d.thread_id.clone()],
            Vec::new(),
        );
        assert_eq!(sent_hydrates.borrow().len(), 2);

        let ev_d = if d_is_error {
            CoreEvent::Error {
                operation: "HydratePinnedThreads".to_owned(),
                message: "S(D) query error".to_owned(),
            }
        } else {
            CoreEvent::PinnedThreadsHydrated {
                threads: Vec::new(),
            }
        };
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: ev_d,
            })],
            2,
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0),
            "M04(d_is_error={d_is_error}): S(D) must cleanly empty RecoveryCoordinator"
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty(),
            "M04(d_is_error={d_is_error}): S(D) must cleanly empty UiStore"
        );
        if !d_is_error {
            assert!(
                store.interaction_submission_state(&key_d).is_none(),
                "M04: S(D) empty reply must clear archived D lock"
            );
        } else {
            assert_eq!(
                store.interaction_submission_state(&key_d),
                Some(SharedSubmissionState::InFlight)
            );
        }
    }

    // -------------------------------------------------------------------------
    // Part 2: 2-root S(A, C) receives ambiguous single-item `[A]` (`len == 1`):
    // original batch exits BOTH layers immediately and emits 1 real bounded follow-up
    // `HydratePinnedThreads([C])`, whose `[]` clears C and leaves (0, 0) in BOTH layers!
    // -------------------------------------------------------------------------
    {
        let thr_a = make_thread("thr-m04-2-a", HarnessKind::Codex);
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(thr_a.clone());

        let store = Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let sent_hydrates: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let h_c = Rc::clone(&sent_hydrates);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::HydratePinnedThreads { thread_ids } = cmd {
                    h_c.borrow_mut().push(thread_ids);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);

        let key_a = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-2-a".to_owned(),
            interaction_id: "ia-m04-2-a".to_owned(),
        };
        let key_c = SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-m04-2-c-arch".to_owned(),
            interaction_id: "ia-m04-2-c".to_owned(),
        };
        for k in [&key_a, &key_c] {
            handle_intent(
                &store,
                UiIntent::ResolveApproval(ApprovalDecision {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: k.thread_id.clone(),
                    interaction_id: k.interaction_id.clone(),
                    approved: true,
                    for_session: false,
                    note: None,
                }),
            );
        }
        let _ = store.mark_accepted_interactions_uncertain();
        let ticket_ac = store.next_reconcile_ticket();
        dispatch_solicited_interaction_reconcile(
            &store,
            ticket_ac,
            vec!["thr-m04-2-a".to_owned(), "thr-m04-2-c-arch".to_owned()],
            Vec::new(),
        );
        assert_eq!(sent_hydrates.borrow().len(), 1);

        // Single-item `[A]` arrives -> settles A, exits original batch completely, and emits 1
        // bounded follow-up `[C]` in `outcome.solicited_reconciles`!
        let out_a = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![thr_a],
                },
            })],
            1,
        );
        assert!(store.interaction_submission_state(&key_a).is_none());
        assert_eq!(
            store.interaction_submission_state(&key_c),
            Some(SharedSubmissionState::InFlight)
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0),
            "M04(single): original S(A,C) must exit RecoveryCoordinator before follow-up dispatch"
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty()
        );
        assert_eq!(out_a.solicited_reconciles.len(), 1);
        assert_eq!(
            out_a.solicited_reconciles[0].1,
            vec!["thr-m04-2-c-arch".to_owned()]
        );

        // Dispatch follow-up `HydratePinnedThreads([C])` -> receives `[]` -> clears C, (0, 0)!
        for (t, local_ids, remote_targets) in out_a.solicited_reconciles {
            dispatch_solicited_interaction_reconcile(&store, t, local_ids, remote_targets);
        }
        assert_eq!(sent_hydrates.borrow().len(), 2);
        assert_eq!(
            sent_hydrates.borrow()[1],
            vec!["thr-m04-2-c-arch".to_owned()]
        );
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            2,
        );
        assert!(
            store.interaction_submission_state(&key_c).is_none(),
            "M04(single): follow-up empty reply must clear archived C lock"
        );
        assert_eq!(
            drv.borrow()
                .recovery
                .pending_solicited_hydrate_counts_for_test(),
            (0, 0)
        );
        assert!(
            store
                .transient
                .borrow()
                .accepted_solicited_hydrate_permits
                .is_empty()
        );
    }
}

#[test]
fn m05_m06_remote_write_unconditional_snapshot_protection_and_same_id_retry_conservation() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::command::{SendDisposition, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::{
        ActiveRemoteThreadState, InitialStoreSnapshot, PendingInteractionKind,
        PendingInteractionRef, ThreadSearchPage, TranscriptPage,
    };
    use workbench_core::peer::{PairedPeerRecord, RemoteResyncReason, RemoteThreadSummary};

    use crate::bridge::dispatch::{
        dispatch_recovery_command, handle_intent, request_manual_interaction_reconcile,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};
    use crate::contracts::{ApprovalDecision, QuestionSubmission};
    use crate::store::{SharedInteractionKey, SharedSubmissionState};

    let rt = Runtime::default();
    let _entered = rt.enter();

    let peer = PairedPeerRecord {
        host_id: "peer-m56".to_owned(),
        display_name: "Peer M56".to_owned(),
        cert_sha256: "fp-m56".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    };
    let rem_summary = RemoteThreadSummary {
        host_id: "peer-m56".to_owned(),
        shared_workspace_id: "sw-m56".to_owned(),
        thread_id: "thr-m56".to_owned(),
        title: "远端 M05/M06".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1,
        total_transcript_items: 10,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 3,
    };
    let empty_page = TranscriptPage {
        thread_id: "thr-m56".to_owned(),
        items: Vec::new(),
        total_items: 10,
        earliest_seq: Some(1),
        latest_seq: Some(10),
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    let item_a = PendingInteractionRef {
        id: "ia-a".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval A".to_owned(),
    };
    let item_q = PendingInteractionRef {
        id: "ia-q".to_owned(),
        kind: PendingInteractionKind::Question,
        summary: "Question Q".to_owned(),
    };
    let item_r = PendingInteractionRef {
        id: "ia-r".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "Approval R".to_owned(),
    };
    let make_snap = || InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads: Vec::new(),
            results: Vec::new(),
            total_matches: 0,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: vec![peer.clone()],
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    };
    let key_a = SharedInteractionKey {
        host_id: Some("peer-m56".to_owned()),
        shared_workspace_id: Some("sw-m56".to_owned()),
        thread_id: "thr-m56".to_owned(),
        interaction_id: "ia-a".to_owned(),
    };
    let key_q = SharedInteractionKey {
        host_id: Some("peer-m56".to_owned()),
        shared_workspace_id: Some("sw-m56".to_owned()),
        thread_id: "thr-m56".to_owned(),
        interaction_id: "ia-q".to_owned(),
    };
    let key_r = SharedInteractionKey {
        host_id: Some("peer-m56".to_owned()),
        shared_workspace_id: Some("sw-m56".to_owned()),
        thread_id: "thr-m56".to_owned(),
        interaction_id: "ia-r".to_owned(),
    };
    let rt_key = ("peer-m56".to_owned(), "thr-m56".to_owned());

    let make_mounted_209_store = || {
        let mut model = WorkbenchStore::empty_state();
        model.paired_peers.push(peer.clone());
        model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened_with_pending(
            "peer-m56".to_owned(),
            "Peer M56".to_owned(),
            rem_summary.clone(),
            empty_page.clone(),
            vec![item_a.clone(), item_q.clone(), item_r.clone()],
            1,
        ));
        let store = Rc::new(UiStore::new(
            model,
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1280.0,
            800.0,
            false,
            None,
            false,
            false,
        ));
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&store.event_observers),
            Rc::clone(&store.intent_handlers),
            store.preflight_review.borrow().clone(),
            Rc::clone(&store.settings_close_interceptors),
            Rc::clone(&store.focus_consumers),
        ));
        let ui_emit = Rc::clone(&store);
        let cx = FeatureCtx {
            store: Rc::clone(&store),
            emit: Rc::new(move |intent| {
                handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install(&cx);
        let sent_writes = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let sw_c = Rc::clone(&sent_writes);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::ResolveRemoteInteraction { interaction_id, .. } = cmd {
                    sw_c.borrow_mut().push(interaction_id);
                }
                Ok(SendDisposition::Queued)
            }));
        }
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &store, None);
        (store, drv, sent_writes)
    };

    // -------------------------------------------------------------------------
    // Part 1 (M05): ZERO UI bus `Lagged`! Plain accepted in-flight A + queued Q ->
    // cleared via (a) `RemoteThreadResynced(Reconnected)` OR (b) same-target `RemoteThreadOpened`
    // -> Q promotes -> A's late ID-less Error MUST keep Q `InFlight` (and A's late Success must
    // retire ONLY A's unobserved attempt), followed by Q's own terminal outcome with 0 auto-replays!
    // -------------------------------------------------------------------------
    for use_opened_snapshot in [false, true] {
        for late_a_is_error in [true, false] {
            for q_succeeds in [true, false] {
                let (store, drv, sent_writes) = make_mounted_209_store();
                handle_intent(
                    &store,
                    UiIntent::ResolveApproval(ApprovalDecision {
                        host_id: Some("peer-m56".to_owned()),
                        shared_workspace_id: Some("sw-m56".to_owned()),
                        thread_id: "thr-m56".to_owned(),
                        interaction_id: "ia-a".to_owned(),
                        approved: true,
                        for_session: false,
                        note: None,
                    }),
                );
                handle_intent(
                    &store,
                    UiIntent::SubmitQuestion(QuestionSubmission {
                        host_id: Some("peer-m56".to_owned()),
                        shared_workspace_id: Some("sw-m56".to_owned()),
                        thread_id: "thr-m56".to_owned(),
                        interaction_id: "ia-q".to_owned(),
                        selected_options: vec!["yes".to_owned()],
                        free_text: None,
                        multi_answers: Vec::new(),
                        cancelled: false,
                    }),
                );
                assert_eq!(*sent_writes.borrow(), vec!["ia-a".to_owned()]);
                assert!(store.transient.borrow().protected_remote_writes.is_empty());

                // Snapshot without A (only Q pending) arrives WITHOUT any UI bus Lagged!
                let snap_ev = if use_opened_snapshot {
                    CoreEvent::RemoteThreadOpened {
                        host_id: "peer-m56".to_owned(),
                        thread: rem_summary.clone(),
                        snapshot: empty_page.clone(),
                        pending_interactions: vec![item_q.clone()],
                        subscription_id: 2,
                    }
                } else {
                    CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m56".to_owned(),
                        thread_id: "thr-m56".to_owned(),
                        items: Vec::new(),
                        latest_seq: Some(10),
                        thread: Some(rem_summary.clone()),
                        pending_interactions: vec![item_q.clone()],
                        reason: RemoteResyncReason::Reconnected,
                    }
                };
                let _ = drv.borrow_mut().process_frames(
                    &store,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: snap_ev,
                    })],
                    1,
                );
                assert!(store.interaction_submission_state(&key_a).is_none());
                assert_eq!(
                    *sent_writes.borrow(),
                    vec!["ia-a".to_owned(), "ia-q".to_owned()]
                );
                assert_eq!(
                    store
                        .transient
                        .borrow()
                        .unobserved_remote_rpc_attempts
                        .get(&rt_key)
                        .map(|q| q.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()),
                    Some(vec!["ia-a".to_owned()]),
                    "M05(opened={use_opened_snapshot}): plain accepted A cleared by snapshot MUST record unobserved RPC attempt"
                );
                assert_eq!(
                    store.interaction_submission_state(&key_q),
                    Some(SharedSubmissionState::InFlight)
                );

                // A's late terminal outcome arrives while Q is in flight!
                if late_a_is_error {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::Error {
                                operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                                message: "late A transport error".to_owned(),
                            },
                        })],
                        2,
                    );
                    assert_eq!(
                        store.interaction_submission_state(&key_q),
                        Some(SharedSubmissionState::InFlight),
                        "M05(opened={use_opened_snapshot}): A's late error MUST NOT prematurely unlock Q"
                    );
                } else {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::RemoteInteractionResolved {
                                host_id: "peer-m56".to_owned(),
                                thread_id: "thr-m56".to_owned(),
                                interaction_id: "ia-a".to_owned(),
                                resolved: true,
                                already_resolved: true,
                                resolution: Some(InteractionResolution::Approved { note: None }),
                                state: ThreadRunState::Idle,
                                pending_interactions: vec![item_q.clone()],
                            },
                        })],
                        2,
                    );
                    assert_eq!(
                        store.interaction_submission_state(&key_q),
                        Some(SharedSubmissionState::InFlight),
                        "M05(opened={use_opened_snapshot}): A's late success retires ONLY A and keeps Q InFlight"
                    );
                }
                assert!(
                    store
                        .transient
                        .borrow()
                        .unobserved_remote_rpc_attempts
                        .is_empty()
                );

                // Q's own terminal outcome arrives!
                if q_succeeds {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 3,
                            event: CoreEvent::RemoteInteractionResolved {
                                host_id: "peer-m56".to_owned(),
                                thread_id: "thr-m56".to_owned(),
                                interaction_id: "ia-q".to_owned(),
                                resolved: true,
                                already_resolved: false,
                                resolution: Some(InteractionResolution::Submitted {
                                    selected_options: vec!["yes".to_owned()],
                                    free_text: None,
                                }),
                                state: ThreadRunState::Idle,
                                pending_interactions: Vec::new(),
                            },
                        })],
                        3,
                    );
                    assert!(store.interaction_submission_state(&key_q).is_none());
                } else {
                    let _ = drv.borrow_mut().process_frames(
                        &store,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 3,
                            event: CoreEvent::Error {
                                operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                                message: "real Q error".to_owned(),
                            },
                        })],
                        3,
                    );
                    assert!(matches!(
                        store.interaction_submission_state(&key_q),
                        Some(SharedSubmissionState::Failed(ref m)) if m.contains("real Q error")
                    ));
                }
                assert_eq!(
                    *sent_writes.borrow(),
                    vec!["ia-a".to_owned(), "ia-q".to_owned()]
                );
            }
        }
    }

    // -------------------------------------------------------------------------
    // Part 2 (M06, REAL 209 mounted): Same-ID retry conservation (`Delta(U + I) = -1`):
    // (a) A1 manually released -> A2 retries same ID -> Q & R queued -> RemoteInteractionResolved(A)
    //     arrives FIRST (must retire ONLY A2, leaving 1 unobserved entry!) -> late Error absorbed
    //     without hurting Q -> Q & R settle cleanly!
    // (b) Reverse: A1's Error arrives BEFORE RemoteInteractionResolved(A) -> A2 stays InFlight ->
    //     RemoteInteractionResolved(A) settles A2 and promotes Q -> Q real error unlocks Q!
    // (c) Two manual releases of same ID (A1, A2 -> unobserved len == 2, NOT deduplicated!) ->
    //     A3 succeeds (unobserved len stays 2!), Q promotes -> 2 old errors absorbed sequentially ->
    //     Q settles -> 0 unobserved, 0 locks!
    // -------------------------------------------------------------------------
    // Helper: bring A1 through Lagged + manual refresh so A1 is Failed & in unobserved!
    let setup_a1_manually_released = || {
        let (store, drv, sent_writes) = make_mounted_209_store();
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let lag = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        for rcmd in lag.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            2,
        );
        for rcmd in init.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-m56".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_a.clone(), item_q.clone(), item_r.clone()],
                    subscription_id: 10,
                },
            })],
            3,
        );
        assert_eq!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::InFlight)
        );
        assert!(request_manual_interaction_reconcile(&store, &key_a));
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-m56".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_a.clone(), item_q.clone(), item_r.clone()],
                    subscription_id: 11,
                },
            })],
            4,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&rt_key)
                .map(std::collections::VecDeque::len),
            Some(1)
        );
        (store, drv, sent_writes)
    };

    // Sub-case 2a: Success FIRST, then late Error!
    {
        let (store, drv, sent_writes) = setup_a1_manually_released();
        // User retries SAME ID A2, then queues Q and R!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["yes".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-r".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-a".to_owned()]
        );

        // One `RemoteInteractionResolved(A)` arrives -> MUST retire ONLY A2 (1 responsibility),
        // keeping `unobserved_remote_rpc_attempts.len() == 1`, and promote Q!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-a".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_q.clone(), item_r.clone()],
                },
            })],
            5,
        );
        assert!(store.interaction_submission_state(&key_a).is_none());
        assert_eq!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&rt_key)
                .map(std::collections::VecDeque::len),
            Some(1),
            "M06(2a): single RemoteInteractionResolved(A) must retire ONLY 1 network attempt, preserving A1 protection!"
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-a".to_owned(), "ia-q".to_owned()]
        );

        // Other attempt's anonymous Error arrives while Q is in flight -> absorbed cleanly!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                    message: "late A1/A2 error".to_owned(),
                },
            })],
            6,
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight),
            "M06(2a): late error from other A attempt MUST NOT unlock in-flight Q!"
        );
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty()
        );

        // Q succeeds -> R promotes -> R succeeds!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 7,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-q".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Submitted {
                        selected_options: vec!["yes".to_owned()],
                        free_text: None,
                    }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_r.clone()],
                },
            })],
            7,
        );
        assert!(store.interaction_submission_state(&key_q).is_none());
        assert_eq!(
            store.interaction_submission_state(&key_r),
            Some(SharedSubmissionState::InFlight)
        );
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 8,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-r".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: Vec::new(),
                },
            })],
            8,
        );
        assert!(store.interaction_submission_state(&key_r).is_none());
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty()
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec![
                "ia-a".to_owned(),
                "ia-a".to_owned(),
                "ia-q".to_owned(),
                "ia-r".to_owned()
            ]
        );
    }

    // Sub-case 2b: A1 Error arrives FIRST while A2 is in flight, then RemoteInteractionResolved(A)!
    {
        let (store, drv, sent_writes) = setup_a1_manually_released();
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["yes".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );

        // A1 anonymous error arrives first -> absorbed, A2 stays InFlight!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                    message: "late A1 error first".to_owned(),
                },
            })],
            5,
        );
        assert_eq!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::InFlight)
        );
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty()
        );

        // A2 succeeds -> clears A2, promotes Q; Q's real error immediately unlocks Q to Failed!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-a".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_q.clone()],
                },
            })],
            6,
        );
        assert!(store.interaction_submission_state(&key_a).is_none());
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 7,
                event: CoreEvent::Error {
                    operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                    message: "real Q failure".to_owned(),
                },
            })],
            7,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::Failed(ref m)) if m.contains("real Q failure")
        ));
        assert_eq!(
            *sent_writes.borrow(),
            vec!["ia-a".to_owned(), "ia-a".to_owned(), "ia-q".to_owned()]
        );
    }

    // Sub-case 2c: TWO manual releases of the SAME ID (`A1`, `A2`) MUST BOTH remain queued
    // (`unobserved.len() == 2`, distinct attempt tokens NOT deduplicated!), then `A3` succeeds +
    // BOTH old errors are absorbed cleanly while protecting Q, finally zeroing out!
    {
        let (store, drv, sent_writes) = setup_a1_manually_released();
        // Submit A2 (fresh attempt token) -> 2nd Lagged -> manual refresh releases A2 too!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        let lag2 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Lagged { missed_from_seq: 5 }],
            5,
        );
        for rcmd in lag2.post_ack_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let init2 = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 6,
                event: CoreEvent::InitialStateLoaded(make_snap()),
            })],
            6,
        );
        for rcmd in init2.recovery_commands {
            let _ = dispatch_recovery_command(&store, rcmd);
        }
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 7,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-m56".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_a.clone(), item_q.clone()],
                    subscription_id: 12,
                },
            })],
            7,
        );
        assert!(request_manual_interaction_reconcile(&store, &key_a));
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 8,
                event: CoreEvent::RemoteThreadOpened {
                    host_id: "peer-m56".to_owned(),
                    thread: rem_summary.clone(),
                    snapshot: empty_page.clone(),
                    pending_interactions: vec![item_a.clone(), item_q.clone()],
                    subscription_id: 13,
                },
            })],
            8,
        );
        assert!(matches!(
            store.interaction_submission_state(&key_a),
            Some(SharedSubmissionState::Failed(_))
        ));
        {
            let tr = store.transient.borrow();
            let q = tr
                .unobserved_remote_rpc_attempts
                .get(&rt_key)
                .expect("two distinct same-ID attempts must be tracked");
            assert_eq!(
                q.len(),
                2,
                "M06(2c): two manual releases of same ID must preserve length == 2"
            );
            assert_eq!(q[0].0, "ia-a");
            assert_eq!(q[1].0, "ia-a");
            assert_ne!(
                q[0].1, q[1].1,
                "M06(2c): distinct attempts must carry distinct attempt tokens"
            );
        }

        // Submit A3 and queue Q!
        handle_intent(
            &store,
            UiIntent::ResolveApproval(ApprovalDecision {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-a".to_owned(),
                approved: true,
                for_session: false,
                note: None,
            }),
        );
        handle_intent(
            &store,
            UiIntent::SubmitQuestion(QuestionSubmission {
                host_id: Some("peer-m56".to_owned()),
                shared_workspace_id: Some("sw-m56".to_owned()),
                thread_id: "thr-m56".to_owned(),
                interaction_id: "ia-q".to_owned(),
                selected_options: vec!["yes".to_owned()],
                free_text: None,
                multi_answers: Vec::new(),
                cancelled: false,
            }),
        );

        // A3 succeeds -> retires ONLY A3, BOTH unobserved A1 & A2 stay intact (`len == 2`), Q promotes!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 9,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-a".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Approved { note: None }),
                    state: ThreadRunState::Idle,
                    pending_interactions: vec![item_q.clone()],
                },
            })],
            9,
        );
        assert_eq!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&rt_key)
                .map(std::collections::VecDeque::len),
            Some(2),
            "M06(2c): A3 success must leave both A1 and A2 unobserved attempts intact"
        );
        assert_eq!(
            store.interaction_submission_state(&key_q),
            Some(SharedSubmissionState::InFlight)
        );

        // Two old anonymous errors arrive sequentially -> BOTH absorbed, Q stays InFlight!
        for (idx, seq) in [(1usize, 10u64), (2usize, 11u64)] {
            let _ = drv.borrow_mut().process_frames(
                &store,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq,
                    event: CoreEvent::Error {
                        operation: "ResolveRemoteInteraction(peer-m56/thr-m56)".to_owned(),
                        message: format!("old A error #{idx}"),
                    },
                })],
                seq,
            );
            assert_eq!(
                store.interaction_submission_state(&key_q),
                Some(SharedSubmissionState::InFlight),
                "M06(2c): old A error #{idx} must NOT unlock in-flight Q"
            );
            let expected_rem = 2 - idx;
            let actual_rem = store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .get(&rt_key)
                .map_or(0, std::collections::VecDeque::len);
            assert_eq!(actual_rem, expected_rem);
        }

        // Q succeeds -> final state 100% zeroed!
        let _ = drv.borrow_mut().process_frames(
            &store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 12,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "peer-m56".to_owned(),
                    thread_id: "thr-m56".to_owned(),
                    interaction_id: "ia-q".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: Some(InteractionResolution::Submitted {
                        selected_options: vec!["yes".to_owned()],
                        free_text: None,
                    }),
                    state: ThreadRunState::Idle,
                    pending_interactions: Vec::new(),
                },
            })],
            12,
        );
        assert!(store.interaction_submission_state(&key_q).is_none());
        assert!(
            store
                .transient
                .borrow()
                .unobserved_remote_rpc_attempts
                .is_empty()
        );
        assert_eq!(
            *sent_writes.borrow(),
            vec![
                "ia-a".to_owned(),
                "ia-a".to_owned(),
                "ia-a".to_owned(),
                "ia-q".to_owned()
            ]
        );
    }
}
