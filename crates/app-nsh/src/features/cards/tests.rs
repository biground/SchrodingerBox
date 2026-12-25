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

use crate::contracts::{CardTargetContext, FeatureCtx, UiIntent, WindowScope};
use crate::features::build_feature_ports;
use crate::store::UiStore;
use crate::theme::{FontConfig, NshTheme, ToastTone, UiPreferences};
use crate::window::Backdrop;

use super::*;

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
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::Error {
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

        // 5. Typography floor guard: zero literal `.text_size(px(N))` with N < 15.0 in UI code,
        //    and all code sizes routed via `card_code_font_px` (>= 13.0).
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
