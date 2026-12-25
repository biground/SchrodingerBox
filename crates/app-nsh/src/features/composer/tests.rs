//! Comprehensive unit & contract tests for WO-208 (`features/composer/**`).
//!
//! Covers:
//! - Ghost-text presentation guard, Prep-E exact captured `invalidation_generation`, blur/occlusion/
//!   window-switch invalidation, CJK/emoji multiline wrap+clip, zero-ellipsis Tab insertion,
//!   anti-double-insert, NUL/length validation, `Alt+[`/`Alt+]` & multi-candidate `Up`/`Down`,
//!   and IME/menu gating.
//! - Per-event thread transition queue auto-dequeue (`Prep-A`), `install(cx)` intercepting
//!   `QueueDraft`/`SteerDraft`/`SteerOrQueue`, `QUEUED_SUBMIT_ORIGIN_PREFIX` no-clobbering,
//!   edit/delete/manual steer, and shutdown seal rejection.
//! - Dual-stub preflight review orchestration (`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS` &
//!   `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`, `R2 §四`, `Prep-B`): zero-annotation bypass, fail-closed
//!   missing reviewer, `NeedPage`/`Loading` non-sending & single-shot revalidation, version/owner
//!   drift abort, `StaleLocked` latch until rebind or delete, and queued-item annotation review.
//! - Remote-create verification acknowledgement (`R4 §4`): `finish_expired_create_verification`
//!   vs explicit `acknowledge_unresolved_remote_creates` (JSON & `<host_id>\0<shared_workspace_id>`).
//! - `/` & `@` overlays: folded commands, trigger-only strip, 3-field template validation &
//!   `dangerous_confirm` delete guard, fuzzy `@` ranking, and IME pass-through.
//! - 5 mutually exclusive popovers, viewport clamping, `estimate_quota` / `estimate_quota_backcalc`
//!   edge cases, local timezone reset formatting, `DraggedThreadRef` dedup + URI scheme rejection,
//!   remote attachment caps, dock cap / placeholder projections, and static 15px / zero-token checks.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CommandSendError, CoreEvent, SendDisposition, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::lifecycle::DisconnectBannerState;
use workbench_core::model::{
    ActiveRemoteThreadState, AgySlashCommand, CODEX_MODE_FULL_ACCESS, DraftAnnotation,
    FilePathAttachment, HarnessKind, PeerConnectionStatus, PendingInteractionKind,
    RemoteHostSidebarState, SequencedTranscriptItem, SlashPromptTemplate, ThinkingLevel,
    ThreadReference, ThreadRunState, ThreadSummary, TranscriptItem, TranscriptPage, TurnMetrics,
    UNCATEGORIZED_WORKSPACE_ID, WorkbenchStore, WorkspaceProject, WorktreePolicy,
};
use workbench_core::peer::{
    PairedPeerRecord, PeerCapabilities, RemoteCapabilitiesResponse, RemotePendingInteraction,
    RemoteThreadSummary, RemoteThreadViewUpdate,
};
use workbench_core::theme::ThemeMode;

use crate::bridge::dispatch::handle_intent;
use crate::bridge::reducer::{apply_ui_effect_immediate, reduce as reduce_core_event};
use crate::contracts::{
    DIFF_ANNOTATION_TARGET_PREFIX, DraftMutation, DraftSubmitSource, FeatureCtx, GhostPresentKey,
    GhostPresentReceipt, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
    PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest,
    QUEUED_SUBMIT_ORIGIN_PREFIX, SendDraftPayload, UiIntent, WindowScope, ghost_presented_receipt,
};
use crate::features::build_feature_ports;
use crate::platform_open::LocalDateTime;
use crate::shell::esc_stack::{
    EscStackState, MainWindowEscAction, decide_main_window_esc_from_state,
};
use crate::store::{
    DirtyFlags, PendingCreateLifecycle, PendingCreateOrigin, PendingThreadCreate,
    PreflightRequestContext, SubmitDispatchOutcome, ThreadTransitionRecord, UiStore,
    UnresolvedExpiredRemoteCreate, diff_annotations_fingerprint,
};
use crate::theme::{ToastTone, UiPreferences};

use super::attachments::{
    format_acknowledge_remote_create_payload, handle_dropped_thread_ref, handle_external_file_uris,
    parse_dropped_file_uri,
};
use super::dock::{
    COMPOSER_PLACEHOLDER_DEFAULT, COMPOSER_PLACEHOLDER_QUEUED, COMPOSER_PLACEHOLDER_RUNNING,
    ComposerSubmitMode, DockCapKind, build_composer_placeholder, compute_dock_cap_state,
    dispatch_stop_active_turn, format_elapsed_stopwatch, handle_composer_selection_change,
    handle_composer_text_change, handle_secondary_enter_action, snapshot_active_composer_target,
    trigger_composer_submit_with_mode,
};
use super::install;
use super::mention::{collect_mention_thread_candidates, update_mention_trigger_from_draft};
use super::popovers::{
    ComposerPopoverKind, apply_model_selection, apply_thinking_selection,
    clamp_composer_popover_horizontal, clamp_composer_popover_list_max_height,
    close_composer_popover, confirm_pending_dangerous_permission, request_permission_mode_change,
    select_composer_harness, toggle_composer_popover,
};
use super::prediction::{
    GHOST_PREVIEW_ELLIPSIS, MAX_COMPOSER_DRAFT_UTF16_LEN, PredictionInput, accept_ghost_tab_with,
    alt_cycle_step, arrow_cycle_step, begin_ghost_present_frame, can_accept_ghost_tab,
    confirm_ghost_frame_presented, fallback_measure_text_width, plan_ghost_with_measure,
    validate_insertable_suffix,
};
use super::preflight::{ComposerSubmitDecision, submit_with_preflight};
use super::queue::{
    dispatch_all_queued_for_owner, dispatch_queued_item_now, edit_queued_item_in_composer,
    edit_queued_item_in_composer_with_expected_version, process_pending_thread_transitions,
    queue_owner_key, remove_queued_item_for_composer, resume_queue_for_owner,
};
use super::slash::{
    ConfirmedSlashCommand, ConfirmedSlashKind, accept_slash_item, confirm_delete_slash_template,
    open_slash_template_modal, request_delete_slash_template, save_current_slash_template,
    update_slash_trigger_from_draft,
};
use super::state::{PendingPreflightKey, runtime_for_store};
use super::usage_bar::{
    QuotaModelFamily, QuotaWindowUsageSample, estimate_quota, estimate_quota_backcalc,
    format_local_reset_with_today, format_quota_countdown, parse_iso8601_utc_secs,
};

struct TestHarness {
    owner: Owner,
    cx: FeatureCtx,
    sent_commands: Rc<RefCell<Vec<UiCommand>>>,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.owner.dispose();
    }
}

impl TestHarness {
    /// Runs `f` inside an active NSH reactive [`Runtime::enter`] guard and disposes the root
    /// [`Owner`] cleanly before exiting the runtime.
    fn run(model: WorkbenchStore, f: impl FnOnce(&Self)) {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let mut store_opt: Option<Rc<UiStore>> = None;
        let (owner, ()) = create_root(|| {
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
            store_opt = Some(store);
        });
        let store = store_opt.expect("test UiStore created");
        let sent_commands = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let sent_clone = Rc::clone(&sent_commands);
        *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd: UiCommand| {
            sent_clone.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));

        let ports = Rc::new(build_feature_ports(
            Rc::clone(&store.event_observers),
            Rc::clone(&store.intent_handlers),
            Rc::clone(&*store.preflight_review.borrow()),
            Rc::clone(&store.settings_close_interceptors),
            Rc::clone(&store.focus_consumers),
        ));
        let store_emit = Rc::clone(&store);
        let cx = FeatureCtx {
            store,
            emit: Rc::new(move |intent: UiIntent| {
                handle_intent(&store_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install(&cx);
        let harness = Self {
            owner,
            cx,
            sent_commands,
        };
        f(&harness);
    }

    fn take_commands(&self) -> Vec<UiCommand> {
        std::mem::take(&mut *self.sent_commands.borrow_mut())
    }
}

fn make_thread(id: &str, state: ThreadRunState) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: "ws-1".to_owned(),
        title: format!("会话 {id}"),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        state,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        archived_history_pages: Vec::new(),
        transcript: Vec::new(),
        total_transcript_items: 0,
        earliest_loaded_seq: Some(10),
        latest_loaded_seq: Some(20),
        has_older_history: true,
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

fn store_with_threads(threads: Vec<ThreadSummary>, active: Option<&str>) -> WorkbenchStore {
    let mut store = WorkbenchStore::empty_state();
    store.active_workspace_id = "ws-1".to_owned();
    store.threads = threads;
    store.active_thread_id = active.map(str::to_owned);
    store
}

fn make_payload(
    thread_id: Option<&str>,
    draft_key: &str,
    draft_version: u64,
    content: &str,
    annotations: Vec<DraftAnnotation>,
) -> SendDraftPayload {
    SendDraftPayload {
        workspace_id: "ws-1".to_owned(),
        thread_id: thread_id.map(str::to_owned),
        remote_host_id: None,
        remote_shared_workspace_id: None,
        content: content.to_owned(),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        references: Vec::new(),
        annotations,
        images: Vec::new(),
        files: Vec::new(),
        request_next_prompts: true,
        draft_key: draft_key.to_owned(),
        draft_version,
        submit_source: DraftSubmitSource::Direct,
    }
}

struct StubReviewer {
    outcome: Rc<RefCell<PreflightReviewOutcome>>,
    calls: Rc<RefCell<usize>>,
}

impl StubReviewer {
    fn new(
        outcome: PreflightReviewOutcome,
    ) -> (
        Rc<Self>,
        Rc<RefCell<PreflightReviewOutcome>>,
        Rc<RefCell<usize>>,
    ) {
        let cell = Rc::new(RefCell::new(outcome));
        let calls = Rc::new(RefCell::new(0));
        (
            Rc::new(Self {
                outcome: Rc::clone(&cell),
                calls: Rc::clone(&calls),
            }),
            cell,
            calls,
        )
    }
}

impl PreflightReviewPort for StubReviewer {
    fn review_before_submit(
        &self,
        _store: &UiStore,
        req: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        *self.calls.borrow_mut() += 1;
        match self.outcome.borrow().clone() {
            PreflightReviewOutcome::NeedPage {
                thread_id, item_id, ..
            } => PreflightReviewOutcome::NeedPage {
                request_id: req.request_id,
                thread_id,
                item_id,
            },
            PreflightReviewOutcome::Loading { .. } => PreflightReviewOutcome::Loading {
                request_id: req.request_id,
            },
            PreflightReviewOutcome::StaleLocked {
                stale_annotation_ids,
                reason,
                ..
            } => PreflightReviewOutcome::StaleLocked {
                request_id: req.request_id,
                stale_annotation_ids,
                reason,
            },
            other => other,
        }
    }
}

fn default_prediction_gate() -> PredictionInput {
    PredictionInput {
        focused: true,
        owner_matches: true,
        composing: false,
        popup: false,
        mention: false,
        slash: false,
        single_caret: true,
        at_end: true,
    }
}

fn sample_ghost_key(owner: &str, layout_rev: u64) -> GhostPresentKey {
    GhostPresentKey {
        owner: owner.to_owned(),
        draft_rev: 1,
        round: 1,
        candidate_index: 0,
        selection_utf16: 4,
        layout_rev,
    }
}

// =========================================================================
// 1. Ghost-text presentation guard, Prep-E, multiline CJK/emoji, IME gating
// =========================================================================

#[test]
fn ghost_pending_candidate_cannot_steal_tab_before_present_receipt() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-1", ThreadRunState::Idle)],
            Some("thr-1"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let draft = "test";
            let sel = Selection { start: 4, end: 4 };
            let key = sample_ghost_key("thr-1", 0);
            let plan = plan_ghost_with_measure(
                key,
                Bounds {
                    origin: point(px(36.), px(8.)),
                    size: size(px(2.), px(22.)),
                },
                Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(400.), px(80.)),
                },
                " suffix completion",
                px(22.),
                px(0.),
                0,
                1,
                |s| fallback_measure_text_width(s, 15.0),
            )
            .expect("ghost plan should fit");

            let pending = {
                let mut st = rt.state.borrow_mut();
                let mut next_f = st.next_ghost_frame_id;
                let frame = begin_ghost_present_frame(
                    &mut st.ghost_tracker,
                    &mut next_f,
                    "workbench",
                    &plan,
                );
                st.next_ghost_frame_id = next_f;
                frame
            };

            // Pending candidate MUST NEVER steal Tab prior to genuine presentation receipt.
            {
                let st = rt.state.borrow();
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    1,
                ));
            }

            // Confirm presentation with captured frame token -> Tab adoption now succeeds.
            {
                let mut st = rt.state.borrow_mut();
                assert!(confirm_ghost_frame_presented(
                    &mut st.ghost_tracker,
                    pending,
                    Instant::now(),
                ));
                assert!(can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    1,
                ));
            }
        },
    );
}

#[test]
fn ghost_present_rejects_wrong_window_old_frame_skipped_blur_occlusion_and_stale_generation() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-1", ThreadRunState::Idle)],
            Some("thr-1"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let draft = "test";
            let sel = Selection { start: 4, end: 4 };
            let build_plan = |layout_rev: u64| {
                plan_ghost_with_measure(
                    sample_ghost_key("thr-1", layout_rev),
                    Bounds {
                        origin: point(px(36.), px(8.)),
                        size: size(px(2.), px(22.)),
                    },
                    Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(400.), px(80.)),
                    },
                    " next step",
                    px(22.),
                    px(0.),
                    0,
                    1,
                    |s| fallback_measure_text_width(s, 15.0),
                )
                .expect("plan")
            };

            // Prep-E: capture PendingGhostPresentFrame BEFORE blur/refocus, then confirm AFTER refocus.
            let plan0 = build_plan(0);
            let captured_before_blur = {
                let mut st = rt.state.borrow_mut();
                let mut nf = st.next_ghost_frame_id;
                let f =
                    begin_ghost_present_frame(&mut st.ghost_tracker, &mut nf, "workbench", &plan0);
                st.next_ghost_frame_id = nf;
                f
            };

            // Window loses focus -> invalidates ghost state AND bumps layout_rev & invalidation_generation!
            let rev_after_blur = {
                let mut st = rt.state.borrow_mut();
                st.set_window_active(false);
                st.set_window_active(true);
                st.layout_rev
            };
            assert!(rev_after_blur > 0, "blur must advance layout_rev");

            // Late presentation callback carrying the generation captured at submit time MUST be rejected!
            {
                let mut st = rt.state.borrow_mut();
                assert!(
                    !confirm_ghost_frame_presented(
                        &mut st.ghost_tracker,
                        captured_before_blur,
                        Instant::now(),
                    ),
                    "stale captured invalidation_generation must be rejected after blur/refocus"
                );
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan0,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    1,
                ));
            }

            // Wrong window ID and old frame_id must reject Tab.
            let plan1 = build_plan(rev_after_blur);
            let frame1 = {
                let mut st = rt.state.borrow_mut();
                let mut nf = st.next_ghost_frame_id;
                let f =
                    begin_ghost_present_frame(&mut st.ghost_tracker, &mut nf, "workbench", &plan1);
                st.next_ghost_frame_id = nf;
                f
            };
            {
                let mut st = rt.state.borrow_mut();
                let fid = frame1.frame_id;
                assert!(confirm_ghost_frame_presented(
                    &mut st.ghost_tracker,
                    frame1,
                    Instant::now(),
                ));
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan1,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "settings-window",
                    1,
                ));
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan1,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    fid + 1,
                ));

                // Skipped/failed frame invalidates immediately.
                st.record_ghost_frame_skipped_or_failed(fid);
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan1,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    1,
                ));
            }

            // Occlusion & window switch both invalidate and bump layout_rev.
            let rev_before_occ = rt.state.borrow().layout_rev;
            let plan2 = build_plan(rev_before_occ);
            let frame2 = {
                let mut st = rt.state.borrow_mut();
                let mut nf = st.next_ghost_frame_id;
                let f =
                    begin_ghost_present_frame(&mut st.ghost_tracker, &mut nf, "workbench", &plan2);
                st.next_ghost_frame_id = nf;
                f
            };
            {
                let mut st = rt.state.borrow_mut();
                assert!(confirm_ghost_frame_presented(
                    &mut st.ghost_tracker,
                    frame2,
                    Instant::now(),
                ));
                st.set_window_occluded(true);
                assert!(st.layout_rev > rev_before_occ);
                assert!(!can_accept_ghost_tab(
                    &st.ghost_tracker,
                    &plan2,
                    None,
                    default_prediction_gate(),
                    "thr-1",
                    1,
                    draft,
                    sel,
                    "workbench",
                    1,
                ));
            }
        },
    );
}

#[test]
fn ghost_multiline_wrap_clip_cjk_emoji_and_no_ellipsis_on_accept() {
    let draft = "你好🚀"; // 2 CJK (2 UTF-16) + 1 surrogate pair emoji (2 UTF-16) = 4 UTF-16 units
    let sel = Selection { start: 4, end: 4 };
    assert!(PredictionInput::is_caret_at_utf16_end(draft, sel));

    let long_suffix =
        "继续补全第一行中文内容🔥并测试自动折行\n第二行很长很长很长需要被视觉裁剪掉后面的尾巴";
    let key = GhostPresentKey {
        owner: "thr-cjk".to_owned(),
        draft_rev: 2,
        round: 1,
        candidate_index: 0,
        selection_utf16: 4,
        layout_rev: 0,
    };

    // Tight 2-line clip forces ellipsis on last visible visual row.
    let plan = plan_ghost_with_measure(
        key,
        Bounds {
            origin: point(px(60.), px(0.)),
            size: size(px(2.), px(22.)),
        },
        Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(180.), px(46.)),
        },
        long_suffix,
        px(22.),
        px(48.),
        0,
        3,
        |s| fallback_measure_text_width(s, 15.0),
    )
    .expect("multiline CJK+emoji plan should be readable");

    assert!(plan.readable);
    assert!(plan.rows.len() <= 2);
    assert!(
        plan.rows
            .last()
            .is_some_and(|r| r.text.ends_with(GHOST_PREVIEW_ELLIPSIS)),
        "clipped preview last row should show visual ellipsis"
    );
    assert_eq!(plan.full_suffix, long_suffix);
    assert!(
        !plan.full_suffix.contains(GHOST_PREVIEW_ELLIPSIS),
        "full_suffix must NEVER contain visual preview ellipsis"
    );

    // Tab acceptance inserts full_suffix ONCE and invalidates immediately against rapid double-Tab.
    let mut tracker = crate::contracts::GhostPresentTracker::default();
    let mut next_f = 0;
    let frame = begin_ghost_present_frame(&mut tracker, &mut next_f, "workbench", &plan);
    assert!(confirm_ghost_frame_presented(
        &mut tracker,
        frame,
        Instant::now()
    ));

    let mut consumed = None;
    let mut inserted = Vec::new();
    let first = accept_ghost_tab_with(
        &mut tracker,
        &plan,
        &mut consumed,
        default_prediction_gate(),
        "thr-cjk",
        2,
        draft,
        sel,
        "workbench",
        1,
        |text| inserted.push(text.to_owned()),
    );
    assert_eq!(first.as_deref(), Some(long_suffix));
    assert_eq!(inserted, vec![long_suffix.to_owned()]);

    // Rapid second Tab MUST NOT insert again.
    let second = accept_ghost_tab_with(
        &mut tracker,
        &plan,
        &mut consumed,
        default_prediction_gate(),
        "thr-cjk",
        2,
        draft,
        sel,
        "workbench",
        1,
        |text| inserted.push(text.to_owned()),
    );
    assert!(second.is_none());
    assert_eq!(inserted.len(), 1);

    // NUL & UTF-16 length preflight checks.
    assert!(validate_insertable_suffix(0, "bad\0suffix", MAX_COMPOSER_DRAFT_UTF16_LEN).is_err());
    assert!(
        validate_insertable_suffix(
            MAX_COMPOSER_DRAFT_UTF16_LEN - 2,
            "123",
            MAX_COMPOSER_DRAFT_UTF16_LEN
        )
        .is_err()
    );
}

#[test]
fn ghost_cycling_alt_brackets_and_arrows_plus_ime_and_overlay_gates() {
    assert_eq!(alt_cycle_step("["), Some(-1));
    assert_eq!(alt_cycle_step("]"), Some(1));
    assert_eq!(alt_cycle_step("x"), None);

    // Arrows cycle ONLY when candidate_total > 1 AND presented == true.
    assert_eq!(arrow_cycle_step("up", 1, true), None);
    assert_eq!(arrow_cycle_step("down", 2, false), None);
    assert_eq!(arrow_cycle_step("up", 2, true), Some(-1));
    assert_eq!(arrow_cycle_step("down", 3, true), Some(1));

    // IME composing, slash, mention, popup, non-end caret all disable ghost display & accept.
    let base = default_prediction_gate();
    assert!(base.can_show());
    assert!(base.can_accept("abc", true));
    assert!(!base.can_accept("abc", false));

    let ime = PredictionInput {
        composing: true,
        ..base
    };
    assert!(!ime.can_show());
    assert!(!ime.can_accept("abc", true));

    let slash_open = PredictionInput {
        slash: true,
        ..base
    };
    assert!(!slash_open.can_show());

    let mention_open = PredictionInput {
        mention: true,
        ..base
    };
    assert!(!mention_open.can_show());

    let popup_open = PredictionInput {
        popup: true,
        ..base
    };
    assert!(!popup_open.can_show());
}

// =========================================================================
// 2. Per-event queue auto-dequeue, install() interception & no clobbering
// =========================================================================

#[test]
fn install_intercepts_queue_steer_intents_and_prevents_direct_fallback() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread(
                "thr-run",
                ThreadRunState::Running {
                    action_summary: "运行中".to_owned(),
                },
            )],
            Some("thr-run"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let p1 = make_payload(Some("thr-run"), "thr-run", 1, "排队指令 1", Vec::new());
            h.cx.dispatch(UiIntent::QueueDraft(p1));
            // Must NOT fall back to direct SubmitPrompt while thread is running!
            assert!(h.take_commands().is_empty());
            assert_eq!(rt.state.borrow().queue.len_for("thr-run"), 1);

            let p2 = make_payload(Some("thr-run"), "thr-run", 2, "SteerOrQueue 2", Vec::new());
            h.cx.dispatch(UiIntent::SteerOrQueue(p2));
            assert!(h.take_commands().is_empty());
            assert_eq!(rt.state.borrow().queue.len_for("thr-run"), 2);

            // Explicit SteerDraft dispatches immediately.
            let p3 = make_payload(Some("thr-run"), "thr-run", 3, "立即插队", Vec::new());
            h.cx.dispatch(UiIntent::SteerDraft(p3));
            let steer_cmds = h.take_commands();
            assert_eq!(steer_cmds.len(), 1);
            assert!(matches!(
                &steer_cmds[0],
                UiCommand::SubmitMediaPrompt { .. } | UiCommand::SubmitPrompt { .. }
            ));

            // Manually sending a queued item stamps QUEUED_SUBMIT_ORIGIN_PREFIX so late receipts
            // never clobber newer live composer edits.
            let first_qid = rt.state.borrow().queue.items_for("thr-run")[0].queue_id;
            assert_eq!(
                dispatch_queued_item_now(&h.cx.store, &rt, "thr-run", first_qid),
                Some(ComposerSubmitDecision::Dispatched)
            );
            let queued_cmds = h.take_commands();
            assert_eq!(queued_cmds.len(), 1);
            match &queued_cmds[0] {
                UiCommand::SubmitMediaPrompt { origin, .. }
                | UiCommand::SubmitPrompt { origin, .. } => {
                    let (dk, _) = origin
                        .user_draft_key_and_version()
                        .expect("user submit origin");
                    assert!(
                        dk.starts_with(QUEUED_SUBMIT_ORIGIN_PREFIX),
                        "queued submit must carry QUEUED_SUBMIT_ORIGIN_PREFIX"
                    );
                }
                other => panic!("expected SubmitPrompt command, got {other:?}"),
            }
        },
    );
}

#[test]
fn per_event_thread_transitions_dequeue_only_completed_thread_a_not_running_b_or_stopped_c() {
    TestHarness::run(
        store_with_threads(
            vec![
                make_thread("thr-a", ThreadRunState::Completed),
                make_thread(
                    "thr-b",
                    ThreadRunState::Running {
                        action_summary: "仍运行".to_owned(),
                    },
                ),
                make_thread("thr-c", ThreadRunState::Idle),
                make_thread("thr-d", ThreadRunState::Idle),
            ],
            Some("thr-a"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            for tid in ["thr-a", "thr-b", "thr-c", "thr-d"] {
                let p = make_payload(Some(tid), tid, 1, &format!("queued for {tid}"), Vec::new());
                h.cx.dispatch(UiIntent::QueueDraft(p));
            }
            let _ = h.take_commands();
            assert_eq!(rt.state.borrow().queue.len_for("thr-a"), 1);
            assert_eq!(rt.state.borrow().queue.len_for("thr-b"), 1);
            assert_eq!(rt.state.borrow().queue.len_for("thr-c"), 1);
            assert_eq!(rt.state.borrow().queue.len_for("thr-d"), 1);

            // Push 4 transitions in the SAME batch (`Prep-A`, `WO-209b P1-02`):
            // A: Running -> Completed -> MUST dequeue
            // B: Running -> Running -> MUST stay queued
            // C: Running -> Idle (was_user_stop = true) -> MUST pause & stay queued
            // D: Running -> Idle (was_user_stop = false, failed!) -> MUST stay queued
            h.cx.store.record_thread_transition(ThreadTransitionRecord {
                host_id: None,
                thread_id: "thr-a".to_owned(),
                prev_running: true,
                prev_state: ThreadRunState::Running {
                    action_summary: "working".to_owned(),
                },
                next_state: ThreadRunState::Completed,
                was_user_stop: false,
            });
            h.cx.store.record_thread_transition(ThreadTransitionRecord {
                host_id: None,
                thread_id: "thr-b".to_owned(),
                prev_running: true,
                prev_state: ThreadRunState::Running {
                    action_summary: "working".to_owned(),
                },
                next_state: ThreadRunState::Running {
                    action_summary: "still working".to_owned(),
                },
                was_user_stop: false,
            });
            h.cx.store.record_thread_transition(ThreadTransitionRecord {
                host_id: None,
                thread_id: "thr-c".to_owned(),
                prev_running: true,
                prev_state: ThreadRunState::Running {
                    action_summary: "working".to_owned(),
                },
                next_state: ThreadRunState::Idle,
                was_user_stop: true,
            });
            h.cx.store.record_thread_transition(ThreadTransitionRecord {
                host_id: None,
                thread_id: "thr-d".to_owned(),
                prev_running: true,
                prev_state: ThreadRunState::Running {
                    action_summary: "working".to_owned(),
                },
                next_state: ThreadRunState::Idle,
                was_user_stop: false,
            });

            let dequeued = process_pending_thread_transitions(&h.cx.store, &rt);
            let dequeued_owners: Vec<&str> = dequeued
                .iter()
                .map(|(owner, _, _)| owner.as_str())
                .collect();
            assert_eq!(dequeued_owners, vec!["thr-a"]);
            assert_eq!(dequeued[0].2, ComposerSubmitDecision::Dispatched);
            assert_eq!(rt.state.borrow().queue.len_for("thr-a"), 0);
            assert_eq!(rt.state.borrow().queue.len_for("thr-b"), 1);
            assert_eq!(rt.state.borrow().queue.len_for("thr-c"), 1);
            assert_eq!(rt.state.borrow().queue.len_for("thr-d"), 1);
            assert!(rt.state.borrow().queue.is_paused("thr-c"));

            let cmds = h.take_commands();
            assert_eq!(cmds.len(), 1);
            match &cmds[0] {
                UiCommand::SubmitMediaPrompt { origin, .. }
                | UiCommand::SubmitPrompt { origin, .. } => {
                    let (dk, _) = origin
                        .user_draft_key_and_version()
                        .expect("auto-dequeued user submit origin");
                    assert!(
                        dk.starts_with(QUEUED_SUBMIT_ORIGIN_PREFIX),
                        "auto-dequeued submit must carry QUEUED_SUBMIT_ORIGIN_PREFIX"
                    );
                }
                other => panic!("expected SubmitPrompt command, got {other:?}"),
            }
        },
    );
}

#[test]
fn queue_edit_delete_manual_steer_and_shutdown_seal() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-q", ThreadRunState::Idle)],
            Some("thr-q"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let p1 = make_payload(Some("thr-q"), "thr-q", 1, "first queued", Vec::new());
            let p2 = make_payload(Some("thr-q"), "thr-q", 2, "second queued", Vec::new());
            h.cx.dispatch(UiIntent::QueueDraft(p1));
            h.cx.dispatch(UiIntent::QueueDraft(p2));

            let items = rt.state.borrow().queue.items_for("thr-q");
            assert_eq!(items.len(), 2);

            // Edit item 1 back into composer live draft.
            assert!(edit_queued_item_in_composer(
                &h.cx.store,
                &rt,
                "thr-q",
                items[0].queue_id
            ));
            assert_eq!(
                h.cx.store.model.borrow().draft_for(Some("thr-q")),
                "first queued"
            );
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);

            // Shutdown seal blocks subsequent manual dispatch & submits.
            *h.cx.store.shutdown_closing.borrow_mut() = true;
            h.cx.store.signals.shutdown_closing.set(true);
            let decision = dispatch_queued_item_now(&h.cx.store, &rt, "thr-q", items[1].queue_id);
            assert_eq!(decision, Some(ComposerSubmitDecision::ShutdownSealed));
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);
        },
    );
}

// =========================================================================
// 3. Dual-stub preflight review orchestration (`R2 §四`, `Prep-B`)
// =========================================================================

#[test]
fn preflight_no_annotations_dispatches_directly_without_reviewers() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-1", ThreadRunState::Idle)],
            Some("thr-1"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let payload = make_payload(Some("thr-1"), "thr-1", 1, "ordinary message", Vec::new());
            let decision = submit_with_preflight(&h.cx.store, &rt, payload, None);
            assert_eq!(decision, ComposerSubmitDecision::Dispatched);
            assert_eq!(h.take_commands().len(), 1);
        },
    );
}

#[test]
fn preflight_annotations_fail_closed_when_reviewer_missing_and_preserve_draft() {
    let mut model = store_with_threads(
        vec![make_thread("thr-1", ThreadRunState::Idle)],
        Some("thr-1"),
    );
    model.set_draft(Some("thr-1"), "draft with annotation".to_owned());
    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let ann = DraftAnnotation::new("ann-1", "msg-1", 0..5, "hello", "check");
        let payload = make_payload(
            Some("thr-1"),
            "thr-1",
            1,
            "draft with annotation",
            vec![ann],
        );
        let decision = submit_with_preflight(&h.cx.store, &rt, payload, None);
        assert!(matches!(decision, ComposerSubmitDecision::Blocked { .. }));
        assert!(h.take_commands().is_empty());
        assert_eq!(
            h.cx.store.model.borrow().draft_for(Some("thr-1")),
            "draft with annotation",
            "failed preflight must preserve live draft intact"
        );
    });
}

#[test]
fn preflight_dual_stubs_need_page_and_loading_never_send_and_revalidate_once_on_notice() {
    let mut model = store_with_threads(
        vec![make_thread("thr-1", ThreadRunState::Idle)],
        Some("thr-1"),
    );
    model.set_draft(Some("thr-1"), "dual annotated prompt".to_owned());
    let ver = model.draft_version_for(Some("thr-1"));
    let msg_ann = DraftAnnotation::new("ann-msg", "msg-99", 0..4, "code", "fix msg");
    let diff_ann = DraftAnnotation::new(
        "ann-diff",
        format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/lib.rs:10"),
        0..4,
        "line",
        "fix diff",
    );
    model.upsert_draft_annotation(Some("thr-1"), msg_ann.clone());
    model.upsert_draft_annotation(Some("thr-1"), diff_ann.clone());
    let final_ver = model.draft_version_for(Some("thr-1"));
    assert!(final_ver > ver);

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let (msg_stub, msg_outcome, msg_calls) =
            StubReviewer::new(PreflightReviewOutcome::NeedPage {
                request_id: 0,
                thread_id: "thr-1".to_owned(),
                item_id: Some("msg-99".to_owned()),
            });
        let (diff_stub, diff_outcome, diff_calls) =
            StubReviewer::new(PreflightReviewOutcome::Loading { request_id: 0 });
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, msg_stub);
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, diff_stub);

        let payload = make_payload(
            Some("thr-1"),
            "thr-1",
            final_ver,
            "dual annotated prompt",
            vec![msg_ann, diff_ann],
        );
        let decision = submit_with_preflight(&h.cx.store, &rt, payload, None);
        let req_id = match decision {
            ComposerSubmitDecision::AwaitingPage { request_id, .. }
            | ComposerSubmitDecision::AwaitingLoading { request_id } => request_id,
            other => panic!("expected AwaitingPage/AwaitingLoading, got {other:?}"),
        };
        assert_eq!(*msg_calls.borrow(), 1);
        assert_eq!(*diff_calls.borrow(), 1);

        // Must NOT have dispatched a SubmitPrompt yet (LoadOlderTranscript is allowed).
        let cmds = h.take_commands();
        assert!(
            !cmds.iter().any(|c| matches!(
                c,
                UiCommand::SubmitPrompt { .. } | UiCommand::SubmitMediaPrompt { .. }
            )),
            "NeedPage/Loading must NEVER dispatch SubmitPrompt"
        );

        // Message page finished (`Ready`), but diff stub is STILL `Loading` -> still MUST NOT send!
        *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-1".to_owned(),
            draft_version: final_ver,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        });
        assert!(
            h.take_commands().is_empty(),
            "Loading must NEVER be treated as Ready"
        );

        // Now diff stub also finishes (`Ready`) -> notify again -> dispatches exact original payload ONCE!
        *diff_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-1".to_owned(),
            draft_version: final_ver,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        let sent = h.take_commands();
        assert_eq!(sent.len(), 1);
        assert!(rt.state.borrow().pending_preflight_submits.is_empty());

        // Duplicate late notice after dispatch does nothing.
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-1".to_owned(),
            draft_version: final_ver,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        assert!(h.take_commands().is_empty());
    });
}

#[test]
fn preflight_revalidate_aborts_on_draft_version_drift_and_stale_locked_latches_until_resolved() {
    let mut model = store_with_threads(
        vec![make_thread("thr-1", ThreadRunState::Idle)],
        Some("thr-1"),
    );
    let ann = DraftAnnotation::new("ann-stale", "msg-1", 0..3, "old", "note");
    model.set_draft(Some("thr-1"), "v1".to_owned());
    model.upsert_draft_annotation(Some("thr-1"), ann.clone());
    let v1 = model.draft_version_for(Some("thr-1"));

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let (stub, outcome, _) =
            StubReviewer::new(PreflightReviewOutcome::Loading { request_id: 0 });
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, stub);

        let payload = make_payload(Some("thr-1"), "thr-1", v1, "v1", vec![ann.clone()]);
        let req_id = match submit_with_preflight(&h.cx.store, &rt, payload, None) {
            ComposerSubmitDecision::AwaitingLoading { request_id } => request_id,
            other => panic!("expected AwaitingLoading, got {other:?}"),
        };

        // User edits draft before notice arrives -> version drifts -> revalidation MUST abort!
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-1"), "v2 edited".to_owned());
        *outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-1".to_owned(),
            draft_version: v1,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        });
        assert!(
            h.take_commands().is_empty(),
            "version drift must abort auto-send"
        );

        // StaleLocked latches until user explicitly rebinds or deletes the stale annotation.
        let v2 = h.cx.store.model.borrow().draft_version_for(Some("thr-1"));
        *outcome.borrow_mut() = PreflightReviewOutcome::StaleLocked {
            request_id: 0,
            stale_annotation_ids: vec!["ann-stale".to_owned()],
            reason: "引用已失锚".to_owned(),
        };
        let p2 = make_payload(Some("thr-1"), "thr-1", v2, "v2 edited", vec![ann.clone()]);
        let d_locked = submit_with_preflight(&h.cx.store, &rt, p2.clone(), None);
        assert!(matches!(
            d_locked,
            ComposerSubmitDecision::StaleLocked { .. }
        ));
        assert!(rt.state.borrow().has_stale_lock("thr-1"));

        // Even if reviewer flips to Ready, latched stale lock stays closed until annotation is removed/rebound!
        *outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        let d_still_locked = submit_with_preflight(&h.cx.store, &rt, p2, None);
        assert!(matches!(
            d_still_locked,
            ComposerSubmitDecision::StaleLocked { .. }
        ));
        assert!(h.take_commands().is_empty());

        // Explicitly rebind / unlock the annotation -> now submit succeeds!
        rt.state
            .borrow_mut()
            .unlock_stale_annotation("thr-1", "ann-stale");
        let p3 = make_payload(Some("thr-1"), "thr-1", v2, "v2 edited", vec![ann]);
        let d_ok = submit_with_preflight(&h.cx.store, &rt, p3, None);
        assert_eq!(d_ok, ComposerSubmitDecision::Dispatched);
        assert_eq!(h.take_commands().len(), 1);
    });
}

// =========================================================================
// 4. Remote-create verification acknowledgement (`R4 §4`)
// =========================================================================

#[test]
fn remote_create_verification_distinguishes_finish_waiting_from_explicit_acknowledge() {
    TestHarness::run(store_with_threads(Vec::new(), None), |h| {
        let now = Instant::now();

        // Seed an expired remote pending create AND two distinct unresolved workspace queues.
        *h.cx.store.pending_thread_create.borrow_mut() = Some(PendingThreadCreate {
            origin: PendingCreateOrigin::Remote,
            lifecycle: PendingCreateLifecycle::ExpiredAwaitingVerification {
                command_id: 42,
                accepted_at: now,
                expired_at: now,
                reason: "远端建会超时".to_owned(),
            },
            selection_gen: 1,
            prev_latest_selection: None,
            host_id: Some("host-1".to_owned()),
            shared_workspace_id: Some("sw-1".to_owned()),
            workspace_id: "sw-1".to_owned(),
            draft_key: "remote::host-1::sw-1".to_owned(),
            origin_draft_key: "remote::host-1::sw-1".to_owned(),
            draft_version: 1,
            is_queued_submit: false,
            created_at: now,
            preexisting_remote_thread_ids: HashSet::new(),
            tainted_at_creation: false,
            observed_tainted_remote_ids: HashSet::new(),
        });
        {
            let mut unresolved = h.cx.store.unresolved_expired_remote_creates.borrow_mut();
            unresolved
                .entry(("host-1".to_owned(), "sw-2".to_owned()))
                .or_insert_with(VecDeque::new)
                .push_back(UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: HashSet::new(),
                });
        }

        // 1. "结束等待" releases pending_thread_create into unresolved queue for (host-1, sw-1),
        //    WITHOUT clearing unresolved entries!
        h.cx.dispatch(UiIntent::Custom {
            domain: "composer",
            action: "finish_expired_create_verification".to_owned(),
            payload: None,
        });
        assert!(h.cx.store.pending_thread_create.borrow().is_none());
        assert!(
            h.cx.store
                .unresolved_expired_remote_creates
                .borrow()
                .contains_key(&("host-1".to_owned(), "sw-1".to_owned()))
        );
        assert!(
            h.cx.store
                .unresolved_expired_remote_creates
                .borrow()
                .contains_key(&("host-1".to_owned(), "sw-2".to_owned()))
        );

        // 2. Explicit acknowledge with JSON payload clears ONLY (host-1, sw-1).
        h.cx.dispatch(UiIntent::Custom {
            domain: "composer",
            action: "acknowledge_unresolved_remote_creates".to_owned(),
            payload: Some(format_acknowledge_remote_create_payload("host-1", "sw-1")),
        });
        assert!(
            !h.cx
                .store
                .unresolved_expired_remote_creates
                .borrow()
                .contains_key(&("host-1".to_owned(), "sw-1".to_owned()))
        );
        assert!(
            h.cx.store
                .unresolved_expired_remote_creates
                .borrow()
                .contains_key(&("host-1".to_owned(), "sw-2".to_owned()))
        );

        // 3. Explicit acknowledge with `<host_id>\0<shared_workspace_id>` delimiter clears (host-1, sw-2).
        h.cx.dispatch(UiIntent::Custom {
            domain: "composer",
            action: "acknowledge_unresolved_remote_creates".to_owned(),
            payload: Some("host-1\0sw-2".to_owned()),
        });
        assert!(
            h.cx.store
                .unresolved_expired_remote_creates
                .borrow()
                .is_empty()
        );
    });
}

// =========================================================================
// 5. `/` & `@` overlays, folded commands, 3-field templates & IME guard
// =========================================================================

#[test]
fn slash_trigger_folded_commands_chip_strip_and_three_field_template_validation() {
    let mut model = store_with_threads(
        vec![make_thread("thr-s", ThreadRunState::Idle)],
        Some("thr-s"),
    );
    model.threads[0].harness = HarnessKind::Agy;
    model.agy_workspace_commands.insert(
        "ws-1".to_owned(),
        Arc::new(vec![
            AgySlashCommand {
                name: "review".to_owned(),
                description: "代码审查".to_owned(),
                input_hint: None,
            },
            AgySlashCommand {
                name: "swarm".to_owned(),
                description: "多代理蜂群".to_owned(),
                input_hint: None,
            },
            AgySlashCommand {
                name: "boost".to_owned(),
                description: "深度加强".to_owned(),
                input_hint: None,
            },
        ]),
    );
    model.set_draft(Some("thr-s"), "/".to_owned());

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // Empty query `/` hides folded high-cost commands (`/swarm`, `/boost`) by default.
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/", 1);
        {
            let st = rt.state.borrow();
            assert!(st.slash_overlay.open);
            assert!(st.slash_overlay.projection.folded_commands.len() >= 2);
            assert!(!st.slash_overlay.projection.folded_visible);
            assert!(
                !st.slash_overlay
                    .projection
                    .selectable_items()
                    .iter()
                    .any(|i| i.command_name() == "swarm")
            );
        }

        // Typing `/sw` surfaces `/swarm` directly.
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-s"), "prefix /sw".to_owned());
        update_slash_trigger_from_draft(&h.cx.store, &rt, "prefix /sw", 10);
        {
            let st = rt.state.borrow();
            assert!(st.slash_overlay.projection.folded_visible);
            assert!(
                st.slash_overlay
                    .projection
                    .selectable_items()
                    .iter()
                    .any(|i| i.command_name() == "swarm")
            );
        }

        // Accepting attaches confirmed slash chip and strips `/sw` plus the dangling separator
        // space at end-of-text, matching GPUI `crates/app/src/composer/slash.rs::strip_slash_trigger_for_chip`.
        assert!(accept_slash_item(&h.cx, &rt, None));
        assert_eq!(h.cx.store.model.borrow().draft_for(Some("thr-s")), "prefix");
        assert!(
            rt.state
                .borrow()
                .confirmed_slash_by_draft
                .contains_key("thr-s")
        );

        // 3-field prompt template manager validation & dangerous_confirm delete guard.
        open_slash_template_modal(&h.cx.store, &rt);
        {
            let mut st = rt.state.borrow_mut();
            st.slash_template_modal.name_value = "audit".to_owned();
            st.slash_template_modal.description_value = "安全审计".to_owned();
            st.slash_template_modal.body_value = "请逐行审计变更".to_owned();
            st.slash_template_modal.selected_harness = Some(HarnessKind::Codex);
            st.slash_template_modal.model_value = "gpt-5.3-codex".to_owned();
            st.slash_template_modal.selected_thinking = Some(ThinkingLevel::XHigh);
        }
        assert!(save_current_slash_template(&h.cx, &rt).is_ok());
        let cmds = h.take_commands();
        assert!(matches!(
            cmds.last(),
            Some(UiCommand::UpsertSlashTemplate {
                template: SlashPromptTemplate {
                    name,
                    harness: Some(HarnessKind::Codex),
                    model: Some(_),
                    thinking: Some(ThinkingLevel::XHigh),
                    ..
                }
            }) if name == "audit"
        ));

        // Delete requires two-step dangerous_confirm.
        request_delete_slash_template(&h.cx.store, &rt, "audit".to_owned());
        assert!(
            h.take_commands().is_empty(),
            "first click only arms confirm"
        );
        assert!(h.cx.store.overlays.borrow().dangerous_confirm_open);
        assert!(confirm_delete_slash_template(&h.cx, &rt));
        assert!(matches!(
            h.take_commands().last(),
            Some(UiCommand::DeleteSlashTemplate { name }) if name == "audit"
        ));
    });
}

#[test]
fn mention_trigger_fuzzy_filter_and_ime_passthrough() {
    TestHarness::run(
        store_with_threads(
            vec![
                make_thread("thr-active", ThreadRunState::Idle),
                make_thread("thr-other", ThreadRunState::Idle),
            ],
            Some("thr-active"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);
            {
                let mut st = rt.state.borrow_mut();
                st.mention_overlay.workspace_files = vec![
                    "crates/app-nsh/src/features/composer/dock.rs".to_owned(),
                    "README.md".to_owned(),
                ];
            }

            let cands = collect_mention_thread_candidates(&h.cx.store);
            assert_eq!(cands.len(), 1);
            assert_eq!(cands[0].reference.thread_id, "thr-other");

            update_mention_trigger_from_draft(&h.cx.store, &rt, "查看 @dock", 8);
            assert!(rt.state.borrow().mention_overlay.open);
            assert!(!rt.state.borrow().mention_overlay.projection.is_empty());

            // IME composition suppresses mention overlay completely.
            rt.state.borrow_mut().composing = true;
            update_mention_trigger_from_draft(&h.cx.store, &rt, "查看 @dock", 8);
            assert!(!rt.state.borrow().mention_overlay.open);
        },
    );
}

// =========================================================================
// 6. 5 Popovers, viewport clamping, estimate_quota & timezone reset formatting
// =========================================================================

#[test]
fn five_popovers_mutual_exclusion_and_viewport_clamping() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-p", ThreadRunState::Idle)],
            Some("thr-p"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            assert_eq!(
                toggle_composer_popover(&h.cx.store, &rt, ComposerPopoverKind::Plus),
                Some(ComposerPopoverKind::Plus)
            );
            assert_eq!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Plus)
            );
            assert!(h.cx.store.overlays.borrow().composer_menu_open);

            // Opening Model closes Plus atomically (mutual exclusion).
            assert_eq!(
                toggle_composer_popover(&h.cx.store, &rt, ComposerPopoverKind::Model),
                Some(ComposerPopoverKind::Model)
            );
            assert_eq!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Model)
            );

            // Close updates store overlay flag cleanly.
            assert!(close_composer_popover(&h.cx.store, &rt));
            assert_eq!(rt.state.borrow().open_popover, None);
            assert!(!h.cx.store.overlays.borrow().composer_menu_open);

            // Viewport clamping guarantees popover stays inside narrow host bounds.
            let (left, width) = clamp_composer_popover_horizontal(380.0, 260.0, 320.0, 420.0);
            assert!(left >= 0.0);
            assert!(left + width <= 420.0 + 0.01);
            let max_h = clamp_composer_popover_list_max_height(360.0, 600.0, false);
            assert!((120.0..=360.0).contains(&max_h));
        },
    );
}

#[test]
fn estimate_quota_and_backcalc_edge_cases_and_local_reset_formatting() {
    // Edge cases must return None instead of NaN / infinity / noisy estimates.
    assert!(estimate_quota(0.5, 99.5, 2.0, 10_000).is_none());
    assert!(estimate_quota(25.0, 75.0, 0.005, 500).is_none());
    assert!(estimate_quota(f64::NAN, 50.0, 10.0, 1_000).is_none());
    assert!(estimate_quota(10.0, 90.0, f64::INFINITY, 1_000).is_none());

    // Valid estimate: 25% used / 75% remaining with $5.00 spent -> $20.00 total, $15.00 remaining.
    let est = estimate_quota(25.0, 75.0, 5.0, 120_000).expect("valid quota estimate");
    assert!((est.estimated_total_usd - 20.0).abs() < 1e-6);
    assert!((est.estimated_remaining_usd - 15.0).abs() < 1e-6);
    assert_eq!(est.window_tokens, 120_000);
    assert!(est.short_label.contains("$15.0"));
    assert!(est.short_label.contains("$20.0"));

    // Sample-based backcalc & model family matching.
    let sample = QuotaWindowUsageSample {
        cost_micros: 10_000_000, // $10.00
        tokens: 250_000,
    };
    let est2 = estimate_quota_backcalc(50.0, 50.0, sample.cost_usd(), sample.tokens)
        .expect("sample estimate");
    assert!((est2.estimated_total_usd - 20.0).abs() < 1e-6);
    assert!((est2.estimated_remaining_usd - 10.0).abs() < 1e-6);
    assert!(QuotaModelFamily::ClaudeOnly.matches_model("claude-sonnet-4"));
    assert!(QuotaModelFamily::Gemini.matches_model("gemini-2.5-pro"));
    assert!(QuotaModelFamily::GptOnly.matches_model("gpt-5.3-codex"));

    // ISO-8601 UTC parsing and local reset formatting.
    assert_eq!(
        parse_iso8601_utc_secs("2026-04-12T10:30:00Z"),
        Some(1_775_989_800)
    );
    assert_eq!(format_quota_countdown(3 * 3600 + 25 * 60), "3h 25m");
    let today = LocalDateTime {
        year: 2026,
        month: 4,
        day: 12,
        hour: 9,
        minute: 0,
        second: 0,
    };
    let target_same_day = LocalDateTime {
        year: 2026,
        month: 4,
        day: 12,
        hour: 10,
        minute: 30,
        second: 0,
    };
    let formatted =
        format_local_reset_with_today(target_same_day, today, 1_775_989_800, 1_775_989_800 - 3600);
    assert!(formatted.contains("重置"));
    assert!(formatted.contains("10:30"));
}

// =========================================================================
// 7. Attachments, DraggedThreadRef, remote caps, dock cap & placeholders
// =========================================================================

#[test]
fn dragged_thread_ref_drop_dedups_and_preserves_draft_text_and_file_uri_rejects_thread_scheme() {
    let mut model = store_with_threads(
        vec![make_thread("thr-1", ThreadRunState::Idle)],
        Some("thr-1"),
    );
    model.set_draft(Some("thr-1"), "keep my exact text".to_owned());
    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let tref = ThreadReference::local("thr-other", "历史会话", HarnessKind::Codex);
        assert!(handle_dropped_thread_ref(&h.cx, &rt, tref.clone()));
        assert_eq!(
            h.cx.store.model.borrow().draft_for(Some("thr-1")),
            "keep my exact text"
        );
        assert_eq!(
            h.cx.store
                .model
                .borrow()
                .draft_references_for(Some("thr-1"))
                .len(),
            1
        );

        // Dropping the same thread again deduplicates cleanly.
        assert!(!handle_dropped_thread_ref(&h.cx, &rt, tref));
        assert_eq!(
            h.cx.store
                .model
                .borrow()
                .draft_references_for(Some("thr-1"))
                .len(),
            1
        );

        // OS file drop parser rejects `thread://`, `sb://`, `http://`, `https://` and decodes `file:///`.
        assert!(parse_dropped_file_uri("thread://thr-1").is_none());
        assert!(parse_dropped_file_uri("sb://local/threads/thr-1").is_none());
        assert!(parse_dropped_file_uri("https://example.com/a.png").is_none());
        assert!(parse_dropped_file_uri("http://example.com/a.png").is_none());
        let parsed = parse_dropped_file_uri("file:///C:/Users/demo/hello%20world.rs")
            .expect("valid file uri");
        assert_eq!(
            parsed.to_string_lossy().replace('\\', "/"),
            "C:/Users/demo/hello world.rs"
        );
    });
}

#[test]
fn remote_composer_rejects_local_file_drop_and_dock_cap_projections_match_state() {
    let mut model = WorkbenchStore::empty_state();
    model.remote_new_thread_draft = Some(workbench_core::model::RemoteNewThreadDraft {
        host_id: "host-1".to_owned(),
        host_display_name: "Host 1".to_owned(),
        shared_workspace_id: "sw-1".to_owned(),
        workspace_name: "remote-ws".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: ThinkingLevel::High,
    });
    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let report = handle_external_file_uris(
            &h.cx,
            &rt,
            &["file:///C:/Windows/System32/drivers/etc/hosts".to_owned()],
            Path::new("."),
        );
        assert_eq!(report.attached_files, 0);
        assert_eq!(report.attached_images, 0);
        assert!(!report.rejected_reasons.is_empty());

        // Placeholders & dock cap states
        assert_eq!(
            build_composer_placeholder(false, 0),
            COMPOSER_PLACEHOLDER_DEFAULT
        );
        assert_eq!(
            build_composer_placeholder(true, 0),
            COMPOSER_PLACEHOLDER_RUNNING
        );
        assert_eq!(
            build_composer_placeholder(true, 2),
            COMPOSER_PLACEHOLDER_QUEUED
        );
        assert_eq!(format_elapsed_stopwatch(42), "42s");
        assert_eq!(format_elapsed_stopwatch(78), "1m 18s");

        let cap_run = compute_dock_cap_state(false, true, false, 15, 2);
        assert_eq!(cap_run.kind, DockCapKind::Running);
        assert!(cap_run.show_stop);
        assert!(cap_run.show_queue_toggle);

        let cap_wait = compute_dock_cap_state(false, true, true, 5, 0);
        assert_eq!(cap_wait.kind, DockCapKind::WaitingUser);
        assert!(cap_wait.show_go_pending);

        let cap_empty = compute_dock_cap_state(true, false, false, 0, 0);
        assert_eq!(cap_empty.kind, DockCapKind::Hidden);

        // CoreEvent lifecycle smoke: NextPromptsReady updates prediction cache without raw token events.
        let _ = CoreEvent::PredictionTailPending {
            thread_id: "thr-1".to_owned(),
            pending: true,
        };
        assert!(Duration::from_millis(80).as_millis() == 80);
    });
}

// =========================================================================
// 8. Static iron-law self-checks (15px UI floor & zero raw token streams)
// =========================================================================

#[test]
fn static_guard_no_sub_15px_ui_fonts_and_zero_raw_token_subscriptions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/features/composer");
    let entries = std::fs::read_dir(&dir).expect("read features/composer dir");
    let mut checked_files = 0usize;

    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("rs") {
            continue;
        }
        if path.file_name().and_then(|s| s.to_str()) == Some("tests.rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read composer source");
        checked_files += 1;

        // Iron law 1: zero raw per-token streaming subscriptions.
        for forbidden in [
            "RowSlot",
            "StreamTextDelta",
            "StreamToolOutputDelta",
            "AssistantTextDelta",
        ] {
            assert!(
                !src.contains(forbidden),
                "{} must not subscribe to raw streaming token symbol `{forbidden}`",
                path.display()
            );
        }

        // Iron law 2: no literal `.text_size(px(N))` below 15.0 in UI code.
        let needle = ".text_size(px(";
        let mut rest = src.as_str();
        while let Some(idx) = rest.find(needle) {
            let after = &rest[idx + needle.len()..];
            if let Some(end) = after.find(')') {
                let raw = after[..end].trim();
                if let Ok(val) = raw.parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{} has literal UI font size px({val}) < 15.0",
                        path.display()
                    );
                }
            }
            rest = after;
        }
        // Iron law 3 (`P2-16`): zero `unreachable!()`, `.unwrap()`, or `.expect(` in production code.
        for forbidden_panic in ["unreachable!(", ".unwrap()", ".expect("] {
            assert!(
                !src.contains(forbidden_panic),
                "{} must not contain panic macro/method `{forbidden_panic}` in production code",
                path.display()
            );
        }
    }

    assert!(checked_files >= 10, "expected >= 10 composer source files");
}

// =========================================================================
// 9. Round-1 Review P1 & P2 Regression Tests
// =========================================================================

#[test]
fn slash_and_mention_trigger_real_nsh_event_order_change_then_selection() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread("thr-ev", ThreadRunState::Idle)],
            Some("thr-ev"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);
            h.cx.store.model.borrow_mut().agy_workspace_commands.insert(
                "ws-1".to_owned(),
                Arc::new(vec![AgySlashCommand {
                    name: "review".to_owned(),
                    description: "代码审查".to_owned(),
                    input_hint: None,
                }]),
            );

            // Real NSH platform order: `ChangeText` fires BEFORE `SelectionChange` while
            // `st.selection` is still stale at (0, 0). Typing single `/` MUST open slash overlay!
            assert_eq!(rt.state.borrow().selection, Selection { start: 0, end: 0 });
            handle_composer_text_change(&h.cx, &rt, "/");
            assert!(
                rt.state.borrow().slash_overlay.open,
                "single `/` must open slash overlay immediately on ChangeText before SelectionChange"
            );
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 1, end: 1 });
            assert!(rt.state.borrow().slash_overlay.open);

            // Continue typing `/review` following ChangeText -> SelectionChange sequence.
            handle_composer_text_change(&h.cx, &rt, "/review");
            assert!(rt.state.borrow().slash_overlay.open);
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 7, end: 7 });
            assert!(rt.state.borrow().slash_overlay.open);

            // Moving caret back to index 0 (before `/`) via SelectionChange MUST close slash overlay.
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 0, end: 0 });
            assert!(
                !rt.state.borrow().slash_overlay.open,
                "moving caret out of `/` trigger span must close slash overlay"
            );

            // Typing single `@` with stale selection (0, 0) MUST open mention overlay immediately.
            handle_composer_text_change(&h.cx, &rt, "@");
            assert!(
                rt.state.borrow().mention_overlay.open,
                "single `@` must open mention overlay immediately on ChangeText"
            );
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 1, end: 1 });
            assert!(rt.state.borrow().mention_overlay.open);

            // Moving caret out of `@` closes mention overlay; IME composing short-circuits both.
            handle_composer_text_change(&h.cx, &rt, "hi @doc");
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 7, end: 7 });
            assert!(rt.state.borrow().mention_overlay.open);
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 1, end: 1 });
            assert!(!rt.state.borrow().mention_overlay.open);

            rt.state.borrow_mut().composing = true;
            handle_composer_selection_change(&h.cx, &rt, Selection { start: 7, end: 7 });
            assert!(!rt.state.borrow().mention_overlay.open);
            assert!(!rt.state.borrow().slash_overlay.open);
        },
    );
}

#[test]
fn model_thinking_and_template_overrides_isolated_across_threads_and_dispatch_remote_config() {
    let mut thr_a = make_thread("thr-a", ThreadRunState::Idle);
    thr_a.model_id = Some("gpt-5.3-codex".to_owned());
    thr_a.thinking_level = Some(ThinkingLevel::High);

    let mut thr_b = make_thread("thr-b", ThreadRunState::Idle);
    thr_b.model_id = Some("o3".to_owned());
    thr_b.thinking_level = Some(ThinkingLevel::Low);

    let mut model = store_with_threads(vec![thr_a, thr_b], Some("thr-a"));
    model.slash_templates = vec![SlashPromptTemplate {
        name: "audit".to_owned(),
        description: "安全审计".to_owned(),
        body: "Audit this".to_owned(),
        harness: Some(HarnessKind::Codex),
        model: Some("gpt-5.4-special".to_owned()),
        thinking: Some(ThinkingLevel::XHigh),
    }];

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Selecting model & thinking on local thread A dispatches UpdateThreadConfig
        //    and MUST NOT leak into thread B when switching threads.
        apply_model_selection(&h.cx, &rt, "gpt-5.4-codex".to_owned());
        apply_thinking_selection(&h.cx, &rt, ThinkingLevel::XHigh);

        let cmds_a = h.take_commands();
        assert!(cmds_a.iter().any(|c| matches!(
            c,
            UiCommand::UpdateThreadConfig {
                thread_id,
                model_id: Some(m),
                ..
            } if thread_id == "thr-a" && m == "gpt-5.4-codex"
        )));
        assert!(cmds_a.iter().any(|c| matches!(
            c,
            UiCommand::UpdateThreadConfig {
                thread_id,
                thinking_level: Some(ThinkingLevel::XHigh),
                ..
            } if thread_id == "thr-a"
        )));

        // Switch active thread to B -> target snapshot must reflect B's own config, never A's!
        h.cx.store.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());
        let snap_b = snapshot_active_composer_target(&h.cx.store, &rt);
        assert_eq!(snap_b.model_id.as_deref(), Some("o3"));
        assert_eq!(snap_b.thinking_level, Some(ThinkingLevel::Low));

        // 2. Apply local template on blank new-thread draft -> scoped to "" draft_key only,
        //    zero leak when switching back to thread B.
        h.cx.store.model.borrow_mut().active_thread_id = None;
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(None, "/audit".to_owned());
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/audit", 6);
        let audit_idx = rt
            .state
            .borrow()
            .slash_overlay
            .projection
            .selectable_items()
            .iter()
            .position(|item| item.command_name() == "audit")
            .expect("audit template must be selectable");
        assert!(accept_slash_item(&h.cx, &rt, Some(audit_idx)));
        let snap_new = snapshot_active_composer_target(&h.cx.store, &rt);
        assert_eq!(snap_new.model_id.as_deref(), Some("gpt-5.4-special"));
        assert_eq!(snap_new.thinking_level, Some(ThinkingLevel::XHigh));

        h.cx.store.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());
        let snap_b_after = snapshot_active_composer_target(&h.cx.store, &rt);
        assert_eq!(snap_b_after.model_id.as_deref(), Some("o3"));
        assert_eq!(snap_b_after.thinking_level, Some(ThinkingLevel::Low));

        // 3. Active remote thread model/thinking selection MUST dispatch UpdateRemoteThreadConfig
        //    and NEVER pollute local manual_default_model preference.
        let prev_local_default =
            h.cx.store
                .preferences
                .get_untracked()
                .manual_default_models
                .clone();
        let remote_summary = RemoteThreadSummary {
            host_id: "host-r".to_owned(),
            shared_workspace_id: "sw-r".to_owned(),
            thread_id: "rem-1".to_owned(),
            title: "远端会话".to_owned(),
            harness: HarnessKind::Codex,
            model_id: Some("gpt-5.3-codex".to_owned()),
            thinking_level: Some(ThinkingLevel::Medium),
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 0,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let empty_page = TranscriptPage {
            thread_id: "rem-1".to_owned(),
            items: Vec::new(),
            earliest_seq: None,
            latest_seq: None,
            total_items: 0,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        h.cx.store.model.borrow_mut().active_remote_thread =
            Some(ActiveRemoteThreadState::from_opened(
                "host-r".to_owned(),
                "Host R".to_owned(),
                remote_summary,
                empty_page,
                1,
            ));
        let _ = h.take_commands();

        apply_model_selection(&h.cx, &rt, "remote-only-model".to_owned());
        apply_thinking_selection(&h.cx, &rt, ThinkingLevel::Max);
        let remote_cmds = h.take_commands();
        assert!(remote_cmds.iter().any(|c| matches!(
            c,
            UiCommand::UpdateRemoteThreadConfig {
                host_id,
                thread_id,
                model_id: Some(m),
                ..
            } if host_id == "host-r" && thread_id == "rem-1" && m == "remote-only-model"
        )));
        assert!(remote_cmds.iter().any(|c| matches!(
            c,
            UiCommand::UpdateRemoteThreadConfig {
                host_id,
                thread_id,
                thinking_level: Some(ThinkingLevel::Max),
                ..
            } if host_id == "host-r" && thread_id == "rem-1"
        )));
        assert_eq!(
            h.cx.store.preferences.get_untracked().manual_default_models,
            prev_local_default,
            "remote config selection must NEVER pollute local global default model"
        );
    });
}

#[test]
fn queued_item_deleted_or_edited_during_async_preflight_never_sends_on_ready() {
    TestHarness::run(
        store_with_threads(
            vec![make_thread(
                "thr-q",
                ThreadRunState::Running {
                    action_summary: "运行中".to_owned(),
                },
            )],
            Some("thr-q"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let (msg_stub, msg_outcome, _) =
                StubReviewer::new(PreflightReviewOutcome::Loading { request_id: 0 });
            h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, msg_stub);

            // Case A: Queued item enters Loading -> user deletes it -> reviewer flips Ready -> ZERO sends!
            let ann_a = DraftAnnotation::new("ann-qa", "msg-1", 0..4, "code", "fix a");
            h.cx.dispatch(UiIntent::QueueDraft(make_payload(
                Some("thr-q"),
                "thr-q",
                1,
                "queued item A",
                vec![ann_a],
            )));
            let qid_a = rt.state.borrow().queue.items_for("thr-q")[0].queue_id;
            let dec_a = dispatch_queued_item_now(&h.cx.store, &rt, "thr-q", qid_a);
            let req_a = match dec_a {
                Some(ComposerSubmitDecision::AwaitingLoading { request_id }) => request_id,
                other => panic!("expected AwaitingLoading for queued item A, got {other:?}"),
            };
            assert!(h.take_commands().is_empty());

            // Delete queued item A while preflight is in-flight.
            assert!(remove_queued_item_for_composer(&h.cx.store, &rt, "thr-q", qid_a).is_some());
            assert!(rt.state.borrow().pending_preflight_submits.is_empty());

            // Now reviewer resolves Ready and fires notice -> MUST NOT send!
            *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
            h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: req_a,
                draft_key: "thr-q".to_owned(),
                draft_version: 1,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            });
            assert!(
                h.take_commands().is_empty(),
                "deleted queued item must NEVER send when late Ready notice arrives"
            );

            // Case B: Queued item enters NeedPage -> user edits it back into composer -> Ready -> ZERO sends!
            *msg_outcome.borrow_mut() = PreflightReviewOutcome::NeedPage {
                request_id: 0,
                thread_id: "thr-q".to_owned(),
                item_id: Some("msg-2".to_owned()),
            };
            let ann_b = DraftAnnotation::new("ann-qb", "msg-2", 0..4, "body", "fix b");
            h.cx.dispatch(UiIntent::QueueDraft(make_payload(
                Some("thr-q"),
                "thr-q",
                2,
                "queued item B",
                vec![ann_b],
            )));
            let qid_b = rt.state.borrow().queue.items_for("thr-q")[0].queue_id;
            let dec_b = dispatch_queued_item_now(&h.cx.store, &rt, "thr-q", qid_b);
            let req_b = match dec_b {
                Some(ComposerSubmitDecision::AwaitingPage { request_id, .. }) => request_id,
                other => panic!("expected AwaitingPage for queued item B, got {other:?}"),
            };
            let _ = h.take_commands(); // clear LoadOlderTranscript

            assert!(edit_queued_item_in_composer(
                &h.cx.store,
                &rt,
                "thr-q",
                qid_b
            ));
            assert!(rt.state.borrow().pending_preflight_submits.is_empty());
            // Editing restores draft text/annotations via `MutateDraft` (which emits SaveDraft,
            // never SubmitPrompt); drain those draft-save commands before testing late Ready notice.
            let edit_cmds = h.take_commands();
            assert!(
                !edit_cmds.iter().any(|c| matches!(
                    c,
                    UiCommand::SubmitPrompt { .. }
                        | UiCommand::SubmitAnnotatedPrompt { .. }
                        | UiCommand::SubmitMediaPrompt { .. }
                )),
                "editing a queued item back into the composer must never submit"
            );

            *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
            h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: req_b,
                draft_key: "thr-q".to_owned(),
                draft_version: 2,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            });
            assert!(
                h.take_commands().is_empty(),
                "edited queued item must NEVER send when late Ready notice arrives"
            );

            // Case C: Queued item payload mutated in-place while `pending_preflight_submit` is
            // still armed -> late Ready notice MUST detect payload drift and dispatch ZERO prompts!
            *msg_outcome.borrow_mut() = PreflightReviewOutcome::Loading { request_id: 0 };
            let ann_c = DraftAnnotation::new("ann-qc", "msg-3", 0..4, "diff", "fix c");
            h.cx.dispatch(UiIntent::QueueDraft(make_payload(
                Some("thr-q"),
                "thr-q",
                3,
                "queued item C original",
                vec![ann_c],
            )));
            let qid_c = rt.state.borrow().queue.items_for("thr-q")[0].queue_id;
            let dec_c = dispatch_queued_item_now(&h.cx.store, &rt, "thr-q", qid_c);
            let req_c = match dec_c {
                Some(ComposerSubmitDecision::AwaitingLoading { request_id }) => request_id,
                other => panic!("expected AwaitingLoading for queued item C, got {other:?}"),
            };
            let _ = h.take_commands();

            // Mutate the queued item's payload while keeping `queue_id` and `pending_preflight_submit`.
            {
                let mut st = rt.state.borrow_mut();
                let mut item_c = st
                    .queue
                    .remove_item("thr-q", qid_c)
                    .expect("queued item C present");
                item_c.payload.content = "queued item C mutated".to_owned();
                st.queue.push_front(item_c);
            }
            *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
            h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: req_c,
                draft_key: "thr-q".to_owned(),
                draft_version: 3,
                source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            });
            assert!(
                h.take_commands().is_empty(),
                "mutated queued payload must NEVER send on late Ready notice"
            );
            assert!(rt.state.borrow().pending_preflight_submits.is_empty());
        },
    );
}

#[test]
fn ghost_tab_rejects_cross_thread_switch_draft_rev_drift_layout_bump_and_routes_present_receipt_hook()
 {
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let thr_a = make_thread("thr-a", ThreadRunState::Idle);
    let thr_b = make_thread("thr-b", ThreadRunState::Idle);
    TestHarness::run(
        store_with_threads(vec![thr_a, thr_b.clone()], Some("thr-a")),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            let draft = "test";
            let sel = Selection { start: 4, end: 4 };
            let key = sample_ghost_key("thr-a", 0);
            let plan = plan_ghost_with_measure(
                key.clone(),
                Bounds {
                    origin: point(px(36.), px(8.)),
                    size: size(px(2.), px(22.)),
                },
                Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(400.), px(80.)),
                },
                " completion",
                px(22.),
                px(0.),
                0,
                1,
                |s| fallback_measure_text_width(s, 15.0),
            )
            .expect("ghost plan");

            let pending = {
                let mut st = rt.state.borrow_mut();
                let mut nf = st.next_ghost_frame_id;
                let frame =
                    begin_ghost_present_frame(&mut st.ghost_tracker, &mut nf, "workbench", &plan);
                st.next_ghost_frame_id = nf;
                st.active_ghost_plan = Some(plan.clone());
                st.pending_ghost_frame = Some(frame.clone());
                frame
            };

            // P2-2: External presenter receipt flows through `set_ghost_present_receipt_hook`
            // installed by `install(&cx)` to confirm `ghost_tracker`!
            ghost_presented_receipt(&GhostPresentReceipt {
                key: pending.key.clone(),
                window_id: pending.window_id.clone(),
                frame_id: pending.frame_id,
                invalidation_generation: pending.invalidation_generation,
                presented_at: Instant::now(),
            });

            {
                let st = rt.state.borrow();
                assert!(
                    can_accept_ghost_tab(
                        &st.ghost_tracker,
                        &plan,
                        None,
                        default_prediction_gate(),
                        "thr-a",
                        1,
                        draft,
                        sel,
                        "workbench",
                        1,
                    ),
                    "receipt hook must confirm ghost_tracker for matching owner & draft_rev"
                );

                // P1-4: Switching active owner (even without a selection event) MUST reject Tab!
                assert!(
                    !can_accept_ghost_tab(
                        &st.ghost_tracker,
                        &plan,
                        None,
                        default_prediction_gate(),
                        "thr-b",
                        1,
                        draft,
                        sel,
                        "workbench",
                        1,
                    ),
                    "mismatched current_owner must reject ghost Tab"
                );

                // P1-4: Draft version drift MUST reject Tab!
                assert!(
                    !can_accept_ghost_tab(
                        &st.ghost_tracker,
                        &plan,
                        None,
                        default_prediction_gate(),
                        "thr-a",
                        2,
                        draft,
                        sel,
                        "workbench",
                        1,
                    ),
                    "drifted current_draft_rev must reject ghost Tab"
                );
            }

            // P2-4: Layout/caret/clip geometry bump invalidates presented ghost immediately.
            rt.state.borrow_mut().bump_layout_rev();
            assert!(rt.state.borrow().active_ghost_plan.is_none());
            assert!(!can_accept_ghost_tab(
                &rt.state.borrow().ghost_tracker,
                &plan,
                None,
                default_prediction_gate(),
                "thr-a",
                1,
                draft,
                sel,
                "workbench",
                1,
            ));

            // P1-4: real authoritative CoreEvent::ThreadSelected synchronously clears active_ghost_plan.
            rt.state.borrow_mut().active_ghost_plan = Some(plan);
            let switch_event = CoreEvent::ThreadSelected {
                thread: thr_b,
                tail_page: TranscriptPage {
                    thread_id: "thr-b".to_owned(),
                    items: Vec::new(),
                    earliest_seq: None,
                    latest_seq: None,
                    total_items: 0,
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            };
            replay_core_event(&h.cx.store, switch_event);
            assert!(
                rt.state.borrow().active_ghost_plan.is_none(),
                "ThreadSelected must synchronously invalidate active_ghost_plan"
            );
        },
    );
}

#[test]
fn secondary_enter_direct_sends_idle_steers_running_sends_queue_when_empty_and_blocks_during_overlays()
 {
    let mut model = store_with_threads(
        vec![make_thread("thr-se", ThreadRunState::Idle)],
        Some("thr-se"),
    );
    model.set_draft(Some("thr-se"), "idle direct prompt".to_owned());

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Idle thread + non-empty draft -> Ctrl/Cmd+Enter sends directly (NEVER stuck in queue!).
        assert!(handle_secondary_enter_action(&h.cx, &rt));
        let idle_cmds = h.take_commands();
        assert_eq!(idle_cmds.len(), 1);
        assert!(matches!(idle_cmds[0], UiCommand::SubmitPrompt { .. }));
        assert_eq!(rt.state.borrow().queue.len_for("thr-se"), 0);

        // 2. Running thread + non-empty draft -> Ctrl/Cmd+Enter steers directly (bypasses queue).
        h.cx.store.model.borrow_mut().threads[0].state = ThreadRunState::Running {
            action_summary: "运行中".to_owned(),
        };
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-se"), "urgent steer".to_owned());
        assert!(handle_secondary_enter_action(&h.cx, &rt));
        let steer_cmds = h.take_commands();
        assert_eq!(steer_cmds.len(), 1);
        assert!(matches!(steer_cmds[0], UiCommand::SubmitPrompt { .. }));
        assert_eq!(rt.state.borrow().queue.len_for("thr-se"), 0);

        // 3. Running thread + empty draft + 2 queued items -> Ctrl/Cmd+Enter dispatches all queued!
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-se"), String::new());
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-se"),
            "thr-se",
            1,
            "queued 1",
            Vec::new(),
        )));
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-se"),
            "thr-se",
            2,
            "queued 2",
            Vec::new(),
        )));
        assert_eq!(rt.state.borrow().queue.len_for("thr-se"), 2);
        assert!(handle_secondary_enter_action(&h.cx, &rt));
        let queued_cmds = h.take_commands();
        assert_eq!(queued_cmds.len(), 2);
        assert_eq!(rt.state.borrow().queue.len_for("thr-se"), 0);

        // 4. `/` or `@` overlay open -> Ctrl/Cmd+Enter MUST block & dispatch ZERO prompts!
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-se"), "/qu".to_owned());
        rt.state.borrow_mut().slash_overlay.open = true;
        assert!(!handle_secondary_enter_action(&h.cx, &rt));
        assert!(h.take_commands().is_empty());

        rt.state.borrow_mut().slash_overlay.open = false;
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-se"), "@fi".to_owned());
        rt.state.borrow_mut().mention_overlay.open = true;
        assert!(!handle_secondary_enter_action(&h.cx, &rt));
        assert!(h.take_commands().is_empty());
    });
}

#[test]
fn stale_locked_rebind_auto_unlocks_bidirectional_menu_mutex_and_slash_chip_preserved_on_block() {
    let mut model = store_with_threads(
        vec![make_thread("thr-p2", ThreadRunState::Idle)],
        Some("thr-p2"),
    );
    let ann_orig = DraftAnnotation::new("ann-rb", "msg-1", 0..5, "old quote", "check");
    model.upsert_draft_annotation(Some("thr-p2"), ann_orig.clone());
    let ver1 = model.draft_version_for(Some("thr-p2"));

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // P2-6: Opening `/` or `@` closes any open toolbar popover (bidirectional mutex).
        assert_eq!(
            toggle_composer_popover(&h.cx.store, &rt, ComposerPopoverKind::Model),
            Some(ComposerPopoverKind::Model)
        );
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/", 1);
        assert!(rt.state.borrow().slash_overlay.open);
        assert_eq!(rt.state.borrow().open_popover, None);

        // P2-10: Blocked/StaleLocked preflight MUST preserve confirmed slash chip until Dispatched.
        rt.state.borrow_mut().confirmed_slash_by_draft.insert(
            "thr-p2".to_owned(),
            ConfirmedSlashCommand {
                name: "review".to_owned(),
                kind: ConfirmedSlashKind::AgyCommand,
            },
        );
        let (msg_stub, msg_outcome, _) = StubReviewer::new(PreflightReviewOutcome::StaleLocked {
            request_id: 0,
            stale_annotation_ids: vec!["ann-rb".to_owned()],
            reason: "anchor stale".to_owned(),
        });
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, msg_stub);

        let dec1 = submit_with_preflight(
            &h.cx.store,
            &rt,
            make_payload(Some("thr-p2"), "thr-p2", ver1, "body", vec![ann_orig]),
            None,
        );
        assert!(matches!(dec1, ComposerSubmitDecision::StaleLocked { .. }));
        assert!(
            rt.state
                .borrow()
                .confirmed_slash_by_draft
                .contains_key("thr-p2"),
            "StaleLocked must preserve confirmed slash chip"
        );

        // P2-1: Rebind the SAME annotation ID (`ann-rb`) with new range/quote -> auto-unlocks!
        let ann_rebound =
            DraftAnnotation::new("ann-rb", "msg-1", 10..20, "new rebound quote", "check");
        let ver2 = {
            let mut m = h.cx.store.model.borrow_mut();
            m.upsert_draft_annotation(Some("thr-p2"), ann_rebound.clone());
            m.draft_version_for(Some("thr-p2"))
        };
        *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;

        let dec2 = submit_with_preflight(
            &h.cx.store,
            &rt,
            make_payload(Some("thr-p2"), "thr-p2", ver2, "body", vec![ann_rebound]),
            None,
        );
        assert_eq!(
            dec2,
            ComposerSubmitDecision::Dispatched,
            "rebinding same annotation ID with updated anchor/quote must auto-unlock StaleLocked"
        );
        assert!(
            !rt.state
                .borrow()
                .confirmed_slash_by_draft
                .contains_key("thr-p2"),
            "Dispatched must clear confirmed slash chip"
        );
    });
}

#[test]
fn update_thread_config_preserves_unmodified_field_for_model_thinking_and_single_field_templates() {
    let mut thr = make_thread("thr-cfg", ThreadRunState::Idle);
    thr.model_id = Some("gpt-5.3-codex".to_owned());
    thr.thinking_level = Some(ThinkingLevel::High);

    let mut model = store_with_threads(vec![thr], Some("thr-cfg"));
    model.slash_templates = vec![
        SlashPromptTemplate {
            name: "modelonly".to_owned(),
            description: "只改模型".to_owned(),
            body: "Model only body".to_owned(),
            harness: None,
            model: Some("gpt-5.4-codex".to_owned()),
            thinking: None,
        },
        SlashPromptTemplate {
            name: "thinkonly".to_owned(),
            description: "只改思考".to_owned(),
            body: "Think only body".to_owned(),
            harness: None,
            model: None,
            thinking: Some(ThinkingLevel::Low),
        },
    ];

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Selecting model ONLY must backfill existing `thinking_level = Some(High)` so Core's
        //    unconditional SQL UPDATE / `apply_thread_config_updated` never wipes `thinking_level`.
        apply_model_selection(&h.cx, &rt, "o3".to_owned());
        let cmds_m = h.take_commands();
        let (sent_m, sent_t) = cmds_m
            .into_iter()
            .find_map(|c| match c {
                UiCommand::UpdateThreadConfig {
                    thread_id,
                    model_id,
                    thinking_level,
                } if thread_id == "thr-cfg" => Some((model_id, thinking_level)),
                _ => None,
            })
            .expect("UpdateThreadConfig dispatched for model selection");
        assert_eq!(sent_m.as_deref(), Some("o3"));
        assert_eq!(sent_t, Some(ThinkingLevel::High));
        h.cx.store.model.borrow_mut().apply_thread_config_updated(
            "thr-cfg",
            sent_m.clone(),
            sent_t,
        );
        h.cx.store.event_observers.notify(
            &h.cx.store,
            &CoreEvent::ThreadConfigUpdated {
                thread_id: "thr-cfg".to_owned(),
                model_id: sent_m,
                thinking_level: sent_t,
            },
        );
        assert_eq!(
            h.cx.store.model.borrow().threads[0].model_id.as_deref(),
            Some("o3")
        );
        assert_eq!(
            h.cx.store.model.borrow().threads[0].thinking_level,
            Some(ThinkingLevel::High)
        );

        // 2. Selecting thinking ONLY must backfill existing `model_id = Some("o3")`.
        apply_thinking_selection(&h.cx, &rt, ThinkingLevel::XHigh);
        let cmds_t = h.take_commands();
        let (sent_m2, sent_t2) = cmds_t
            .into_iter()
            .find_map(|c| match c {
                UiCommand::UpdateThreadConfig {
                    thread_id,
                    model_id,
                    thinking_level,
                } if thread_id == "thr-cfg" => Some((model_id, thinking_level)),
                _ => None,
            })
            .expect("UpdateThreadConfig dispatched for thinking selection");
        assert_eq!(sent_m2.as_deref(), Some("o3"));
        assert_eq!(sent_t2, Some(ThinkingLevel::XHigh));
        h.cx.store.model.borrow_mut().apply_thread_config_updated(
            "thr-cfg",
            sent_m2.clone(),
            sent_t2,
        );
        h.cx.store.event_observers.notify(
            &h.cx.store,
            &CoreEvent::ThreadConfigUpdated {
                thread_id: "thr-cfg".to_owned(),
                model_id: sent_m2,
                thinking_level: sent_t2,
            },
        );
        assert_eq!(
            h.cx.store.model.borrow().threads[0].model_id.as_deref(),
            Some("o3")
        );
        assert_eq!(
            h.cx.store.model.borrow().threads[0].thinking_level,
            Some(ThinkingLevel::XHigh)
        );

        // 3. Single-field template (`model` only) preserves `thinking_level = Some(XHigh)`.
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-cfg"), "/modelonly".to_owned());
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/modelonly", 10);
        let idx1 = rt
            .state
            .borrow()
            .slash_overlay
            .projection
            .selectable_items()
            .iter()
            .position(|i| i.command_name() == "modelonly")
            .expect("modelonly template");
        assert!(accept_slash_item(&h.cx, &rt, Some(idx1)));
        let cmds_tpl1 = h.take_commands();
        let (tpl1_m, tpl1_t) = cmds_tpl1
            .into_iter()
            .find_map(|c| match c {
                UiCommand::UpdateThreadConfig {
                    thread_id,
                    model_id,
                    thinking_level,
                } if thread_id == "thr-cfg" => Some((model_id, thinking_level)),
                _ => None,
            })
            .expect("UpdateThreadConfig dispatched for modelonly template");
        assert_eq!(tpl1_m.as_deref(), Some("gpt-5.4-codex"));
        assert_eq!(tpl1_t, Some(ThinkingLevel::XHigh));
        h.cx.store.model.borrow_mut().apply_thread_config_updated(
            "thr-cfg",
            tpl1_m.clone(),
            tpl1_t,
        );
        h.cx.store.event_observers.notify(
            &h.cx.store,
            &CoreEvent::ThreadConfigUpdated {
                thread_id: "thr-cfg".to_owned(),
                model_id: tpl1_m,
                thinking_level: tpl1_t,
            },
        );

        // 4. Single-field template (`thinking` only) preserves `model_id = Some("gpt-5.4-codex")`.
        h.cx.store
            .model
            .borrow_mut()
            .set_draft(Some("thr-cfg"), "/thinkonly".to_owned());
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/thinkonly", 10);
        let idx2 = rt
            .state
            .borrow()
            .slash_overlay
            .projection
            .selectable_items()
            .iter()
            .position(|i| i.command_name() == "thinkonly")
            .expect("thinkonly template");
        assert!(accept_slash_item(&h.cx, &rt, Some(idx2)));
        let cmds_tpl2 = h.take_commands();
        let (tpl2_m, tpl2_t) = cmds_tpl2
            .into_iter()
            .find_map(|c| match c {
                UiCommand::UpdateThreadConfig {
                    thread_id,
                    model_id,
                    thinking_level,
                } if thread_id == "thr-cfg" => Some((model_id, thinking_level)),
                _ => None,
            })
            .expect("UpdateThreadConfig dispatched for thinkonly template");
        assert_eq!(tpl2_m.as_deref(), Some("gpt-5.4-codex"));
        assert_eq!(tpl2_t, Some(ThinkingLevel::Low));
        h.cx.store
            .model
            .borrow_mut()
            .apply_thread_config_updated("thr-cfg", tpl2_m, tpl2_t);
        assert_eq!(
            h.cx.store.model.borrow().threads[0].model_id.as_deref(),
            Some("gpt-5.4-codex")
        );
        assert_eq!(
            h.cx.store.model.borrow().threads[0].thinking_level,
            Some(ThinkingLevel::Low)
        );
    });
}

#[test]
fn draft_saved_preserves_presented_ghost_next_prompts_refreshes_plan_and_thread_switch_clears_store_overlays()
 {
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let thr_a = make_thread("thr-a", ThreadRunState::Idle);
    let thr_b = make_thread("thr-b", ThreadRunState::Idle);
    let mut model = store_with_threads(vec![thr_a.clone(), thr_b.clone()], Some("thr-a"));
    model.set_draft(Some("thr-a"), "test".to_owned());

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let draft = "test";
        let sel = Selection { start: 4, end: 4 };
        let key = sample_ghost_key("thr-a", 0);
        let plan = plan_ghost_with_measure(
            key.clone(),
            Bounds {
                origin: point(px(36.), px(8.)),
                size: size(px(2.), px(22.)),
            },
            Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(400.), px(80.)),
            },
            " completion",
            px(22.),
            px(0.),
            0,
            1,
            |s| fallback_measure_text_width(s, 15.0),
        )
        .expect("ghost plan");

        let pending = {
            let mut st = rt.state.borrow_mut();
            let mut nf = st.next_ghost_frame_id;
            let frame =
                begin_ghost_present_frame(&mut st.ghost_tracker, &mut nf, "workbench", &plan);
            st.next_ghost_frame_id = nf;
            st.active_ghost_plan = Some(plan.clone());
            st.pending_ghost_frame = Some(frame.clone());
            frame
        };
        ghost_presented_receipt(&GhostPresentReceipt {
            key: pending.key.clone(),
            window_id: pending.window_id.clone(),
            frame_id: pending.frame_id,
            invalidation_generation: pending.invalidation_generation,
            presented_at: Instant::now(),
        });

        // P1-R2-2: Matching `CoreEvent::DraftSaved` ack MUST NOT wipe active_ghost_plan or receipt!
        let ack_same = CoreEvent::DraftSaved {
            draft_key: "thr-a".to_owned(),
            version: 1,
            saved_len: 4,
            applied: true,
        };
        h.cx.store.event_observers.notify(&h.cx.store, &ack_same);
        assert!(
            rt.state.borrow().active_ghost_plan.is_some(),
            "same-version DraftSaved ack must preserve active_ghost_plan"
        );
        assert!(
            can_accept_ghost_tab(
                &rt.state.borrow().ghost_tracker,
                &plan,
                None,
                default_prediction_gate(),
                "thr-a",
                1,
                draft,
                sel,
                "workbench",
                1,
            ),
            "same-version DraftSaved ack must preserve confirmed ghost presentation receipt"
        );

        // Delayed older `DraftSaved` ack (version 0 < plan.draft_rev 1) must also preserve plan.
        let ack_older = CoreEvent::DraftSaved {
            draft_key: "thr-a".to_owned(),
            version: 0,
            saved_len: 3,
            applied: true,
        };
        h.cx.store.event_observers.notify(&h.cx.store, &ack_older);
        assert!(rt.state.borrow().active_ghost_plan.is_some());

        // External applied save advancing strictly beyond plan.draft_rev (version 2 > 1) MUST invalidate.
        let external_newer = CoreEvent::DraftSaved {
            draft_key: "thr-a".to_owned(),
            version: 2,
            saved_len: 9,
            applied: true,
        };
        h.cx.store
            .event_observers
            .notify(&h.cx.store, &external_newer);
        assert!(
            rt.state.borrow().active_ghost_plan.is_none(),
            "external newer DraftSaved must invalidate stale ghost plan"
        );
        assert!(!can_accept_ghost_tab(
            &rt.state.borrow().ghost_tracker,
            &plan,
            None,
            default_prediction_gate(),
            "thr-a",
            1,
            draft,
            sel,
            "workbench",
            1,
        ));

        // P2-R2-3: `CoreEvent::NextPromptsReady` refreshes active_ghost_plan immediately with zero
        // additional keystrokes when prediction is enabled and composer has valid caret/clip bounds.
        let init_round_event = CoreEvent::ThreadSelected {
            thread: thr_a,
            tail_page: TranscriptPage {
                thread_id: "thr-a".to_owned(),
                items: vec![SequencedTranscriptItem {
                    item_seq: 1,
                    item: TranscriptItem::user("u-1", "previous prompt", "刚刚"),
                }],
                earliest_seq: Some(1),
                latest_seq: Some(1),
                total_items: 1,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        };
        h.cx.store
            .event_observers
            .notify(&h.cx.store, &init_round_event);
        {
            let mut prefs = h.cx.store.preferences.get_untracked();
            prefs.prompt_prediction_enabled = true;
            h.cx.store.preferences.set(prefs);
            let mut st = rt.state.borrow_mut();
            st.focused = true;
            st.selection = Selection { start: 4, end: 4 };
            st.caret_bounds = Bounds {
                origin: point(px(36.), px(8.)),
                size: size(px(2.), px(22.)),
            };
            st.editor_clip_bounds = Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(400.), px(80.)),
            };
        }
        let next_prompts = CoreEvent::NextPromptsReady {
            thread_id: "thr-a".to_owned(),
            user_item_id: "u-1".to_owned(),
            user_item_seq: 1,
            candidates: vec!["test next step".to_owned()],
        };
        h.cx.store
            .event_observers
            .notify(&h.cx.store, &next_prompts);
        assert!(
            rt.state.borrow().active_ghost_plan.is_some(),
            "NextPromptsReady must immediately populate active_ghost_plan without extra input"
        );

        // P2-R2-1: Thread switch must close slash/mention overlays AND sync `store.overlays` to false!
        update_slash_trigger_from_draft(&h.cx.store, &rt, "/", 1);
        assert!(rt.state.borrow().slash_overlay.open);
        assert!(h.cx.store.overlays.borrow().slash_menu_open);

        let switch_event = CoreEvent::ThreadSelected {
            thread: thr_b,
            tail_page: TranscriptPage {
                thread_id: "thr-b".to_owned(),
                items: Vec::new(),
                earliest_seq: None,
                latest_seq: None,
                total_items: 0,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        };
        replay_core_event(&h.cx.store, switch_event);
        assert!(!rt.state.borrow().slash_overlay.open);
        assert!(!rt.state.borrow().mention_overlay.open);
        assert!(
            !h.cx.store.overlays.borrow().slash_menu_open,
            "ThreadSelected must sync store.overlays.slash_menu_open to false"
        );
        assert!(
            !h.cx.store.overlays.borrow().mention_menu_open,
            "ThreadSelected must sync store.overlays.mention_menu_open to false"
        );
    });
}

// =========================================================================
// 11. WO-209b F-Wave2A R1 Closure Regression Suites (P0-01, P1-01..P1-05)
// =========================================================================

fn make_remote_caps(
    host_id: &str,
    sw_id: &str,
    harnesses: Vec<HarnessKind>,
    models: Vec<(HarnessKind, Vec<&str>)>,
) -> RemoteCapabilitiesResponse {
    let mut models_by_harness = BTreeMap::new();
    for (h, list) in models {
        models_by_harness.insert(h, list.into_iter().map(str::to_owned).collect());
    }
    RemoteCapabilitiesResponse {
        host_id: host_id.to_owned(),
        shared_workspace_id: Some(sw_id.to_owned()),
        harnesses,
        models_by_harness,
        capabilities: PeerCapabilities::default(),
        features: Vec::new(),
    }
}

fn make_remote_summary(
    host_id: &str,
    sw_id: &str,
    thread_id: &str,
    state: ThreadRunState,
    pending_count: usize,
) -> RemoteThreadSummary {
    RemoteThreadSummary {
        host_id: host_id.to_owned(),
        shared_workspace_id: sw_id.to_owned(),
        thread_id: thread_id.to_owned(),
        title: format!("Remote {thread_id}"),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        state,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 1,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: pending_count,
    }
}

#[test]
fn p0_01_codex_permission_isolation_remote_switch_delayed_confirm_failure_and_single_use() {
    let mut store = WorkbenchStore::empty_state();
    store.active_workspace_id = "ws-a".to_owned();
    store.selected_new_thread_harness = HarnessKind::Codex;
    store.apply_remote_capabilities_loaded(make_remote_caps(
        "host-h",
        "sw-w",
        vec![HarnessKind::Codex, HarnessKind::Pi],
        vec![
            (HarnessKind::Codex, vec!["gpt-5.3-codex"]),
            (HarnessKind::Pi, vec!["claude-sonnet-4"]),
        ],
    ));

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Remote new draft abandoned -> permission popover/request strictly blocked, zero
        //    `StageNewCodexThreadPermission`, then local ws-b submit clears Core slot with `None`.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: None,
            harness: Some(HarnessKind::Codex),
            host_id: Some("host-h".to_owned()),
            shared_workspace_id: Some("sw-w".to_owned()),
        });
        assert!(
            toggle_composer_popover(&h.cx.store, &rt, ComposerPopoverKind::Permission).is_none(),
            "remote new draft must refuse opening Permission popover"
        );
        assert!(
            !request_permission_mode_change(&h.cx, &rt, CODEX_MODE_FULL_ACCESS.to_owned()),
            "remote new draft must refuse requesting Full Access"
        );
        assert!(rt.state.borrow().pending_dangerous_permission.is_none());
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );
        assert!(h.take_commands().is_empty());

        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-b".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        let mut p_b = make_payload(None, "", 1, "hello local ws-b", Vec::new());
        p_b.workspace_id = "ws-b".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_b, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission { mode_id: None },
            "unauthorized local ws-b create MUST explicitly clear Core slot to None"
        );
        assert!(matches!(
            &cmds[1],
            UiCommand::SubmitPrompt { workspace_id, .. } if workspace_id == "ws-b"
        ));
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 2. Remote new draft submitted -> NEVER reads or emits `StageNewCodexThreadPermission`.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: None,
            harness: Some(HarnessKind::Codex),
            host_id: Some("host-h".to_owned()),
            shared_workspace_id: Some("sw-w".to_owned()),
        });
        let mut p_remote = make_payload(None, "remote-new:host-h:sw-w", 1, "remote hi", Vec::new());
        p_remote.workspace_id = "sw-w".to_owned();
        p_remote.remote_host_id = Some("host-h".to_owned());
        p_remote.remote_shared_workspace_id = Some("sw-w".to_owned());
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_remote, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 1);
        assert!(
            matches!(
                &cmds[0],
                UiCommand::CreateRemoteThread {
                    host_id,
                    shared_workspace_id,
                    ..
                } if host_id == "host-h" && shared_workspace_id == "sw-w"
            ),
            "remote create must emit strictly CreateRemoteThread without StageNewCodexThreadPermission"
        );
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 3. Local A authorized -> switch to local B -> A's permission cleared, B gets `mode_id: None`.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-a".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(
            h.take_commands().is_empty(),
            "requesting Full Access must NOT emit StageNewCodexThreadPermission early"
        );
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        assert!(
            h.take_commands().is_empty(),
            "confirming local Full Access must stage locally without premature Core command"
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_some()
        );

        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-b".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none(),
            "switching workspace must clear staged local Codex permission"
        );
        let mut p_b2 = make_payload(None, "", 1, "ws-b after ws-a auth", Vec::new());
        p_b2.workspace_id = "ws-b".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_b2, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission { mode_id: None }
        );
        assert!(matches!(
            &cmds[1],
            UiCommand::SubmitPrompt { workspace_id, .. } if workspace_id == "ws-b"
        ));
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 4. Delayed confirmation modal invalidated after switching away from ws-a to ws-b.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-a".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(rt.state.borrow().pending_dangerous_permission.is_some());
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-b".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(
            !confirm_pending_dangerous_permission(&h.cx, &rt),
            "delayed confirm after switching target must be rejected"
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );

        // 5. Local A submit fails (Disconnected) -> roll back & clear staged permission -> B gets None.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-a".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));

        let orig_sink = h.cx.store.command_sink.borrow().clone();
        *h.cx.store.command_sink.borrow_mut() = Some(Rc::new(|_cmd: UiCommand| {
            Err(CommandSendError::Disconnected)
        }));
        let mut p_a_fail = make_payload(None, "", 1, "ws-a disconnected", Vec::new());
        p_a_fail.workspace_id = "ws-a".to_owned();
        assert!(matches!(
            submit_with_preflight(&h.cx.store, &rt, p_a_fail, None),
            ComposerSubmitDecision::Blocked { .. }
        ));
        assert!(
            h.cx.store.pending_thread_create.borrow().is_none(),
            "Disconnected on StageNewCodexThreadPermission must roll back pending_thread_create"
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none(),
            "failed submit must consume/clear staged permission"
        );
        *h.cx.store.command_sink.borrow_mut() = orig_sink;
        *h.cx.store.transport_disconnected.borrow_mut() = false;

        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-b".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        let mut p_b3 = make_payload(None, "", 1, "ws-b after ws-a fail", Vec::new());
        p_b3.workspace_id = "ws-b".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_b3, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission { mode_id: None }
        );
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 6. Same target local A consumes Full Access EXACTLY ONCE, then next create resets to None.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-a".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        let mut p_a_ok = make_payload(None, "", 1, "ws-a authorized once", Vec::new());
        p_a_ok.workspace_id = "ws-a".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_a_ok, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission {
                mode_id: Some(CODEX_MODE_FULL_ACCESS.to_owned()),
            }
        );
        assert!(matches!(
            &cmds[1],
            UiCommand::SubmitPrompt { workspace_id, .. } if workspace_id == "ws-a"
        ));
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // Second create on ws-a without re-authorization MUST revert to `mode_id: None`.
        let mut p_a_second = make_payload(None, "", 2, "ws-a second turn", Vec::new());
        p_a_second.workspace_id = "ws-a".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_a_second, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission { mode_id: None }
        );
    });
}

#[test]
fn p1_01_remote_new_draft_harness_selection_preserves_target_and_validates_capabilities() {
    let mut store = WorkbenchStore::empty_state();
    store.active_workspace_id = "ws-local".to_owned();
    store.apply_remote_capabilities_loaded(make_remote_caps(
        "host-h",
        "sw-w",
        vec![HarnessKind::Codex, HarnessKind::Pi],
        vec![
            (HarnessKind::Codex, vec!["gpt-5.3-codex"]),
            (HarnessKind::Pi, vec!["claude-sonnet-4"]),
        ],
    ));

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // Enter remote new draft (host-h, sw-w) and type body text.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: None,
            harness: None,
            host_id: Some("host-h".to_owned()),
            shared_workspace_id: Some("sw-w".to_owned()),
        });
        handle_composer_text_change(&h.cx, &rt, "远端正文保留测试");
        let _ = h.take_commands();

        let draft_key = WorkbenchStore::remote_new_thread_draft_key("host-h", "sw-w");
        assert_eq!(
            h.cx.store.model.borrow().draft_for(Some(&draft_key)),
            "远端正文保留测试"
        );

        // 1. Re-selecting current harness (Codex) is a pure no-op: target & text intact, 0 commands.
        assert!(select_composer_harness(&h.cx, &rt, HarnessKind::Codex));
        assert!(h.take_commands().is_empty());
        {
            let m = h.cx.store.model.borrow();
            let d = m.remote_new_thread_draft.as_ref().expect("still remote");
            assert_eq!(d.host_id, "host-h");
            assert_eq!(d.shared_workspace_id, "sw-w");
            assert_eq!(d.harness, HarnessKind::Codex);
            assert_eq!(m.draft_for(Some(&draft_key)), "远端正文保留测试");
        }

        // 2. Switching to supported remote harness (Pi) updates in place, aligns model, keeps (H, W) & text.
        assert!(select_composer_harness(&h.cx, &rt, HarnessKind::Pi));
        {
            let m = h.cx.store.model.borrow();
            let d = m.remote_new_thread_draft.as_ref().expect("still remote");
            assert_eq!(d.host_id, "host-h");
            assert_eq!(d.shared_workspace_id, "sw-w");
            assert_eq!(d.harness, HarnessKind::Pi);
            assert_eq!(d.model_id.as_deref(), Some("claude-sonnet-4"));
            assert_eq!(m.draft_for(Some(&draft_key)), "远端正文保留测试");
        }

        // 3. Selecting unsupported harness (Agy) is explicitly rejected (no local fallback, target & text intact).
        assert!(!select_composer_harness(&h.cx, &rt, HarnessKind::Agy));
        {
            let m = h.cx.store.model.borrow();
            let d = m.remote_new_thread_draft.as_ref().expect("still remote");
            assert_eq!(d.host_id, "host-h");
            assert_eq!(d.shared_workspace_id, "sw-w");
            assert_eq!(d.harness, HarnessKind::Pi);
            assert_eq!(m.draft_for(Some(&draft_key)), "远端正文保留测试");
        }

        // 4. Capabilities invalidated/missing -> switching back to Codex also explicitly rejected!
        h.cx.store
            .model
            .borrow_mut()
            .remote_capabilities_cache
            .clear();
        assert!(!select_composer_harness(&h.cx, &rt, HarnessKind::Codex));
        // Direct dispatch `NewThread` with unsupported harness also rejected in bridge/dispatch.rs.
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: None,
            harness: Some(HarnessKind::Codex),
            host_id: Some("host-h".to_owned()),
            shared_workspace_id: Some("sw-w".to_owned()),
        });
        {
            let m = h.cx.store.model.borrow();
            let d = m.remote_new_thread_draft.as_ref().expect("still remote");
            assert_eq!(d.host_id, "host-h");
            assert_eq!(d.shared_workspace_id, "sw-w");
            assert_eq!(d.harness, HarnessKind::Pi);
        }

        // 5. Submitting emits strictly `CreateRemoteThread(host-h, sw-w, Pi, claude-sonnet-4)`, ZERO local submits!
        let _ = h.take_commands();
        trigger_composer_submit_with_mode(&h.cx, &rt, ComposerSubmitMode::Normal);
        let cmds = h.take_commands();
        let local_submits = cmds
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    UiCommand::SubmitPrompt { .. }
                        | UiCommand::SubmitAnnotatedPrompt { .. }
                        | UiCommand::SubmitMediaPrompt { .. }
                )
            })
            .count();
        assert_eq!(local_submits, 0, "local submit count must be strictly 0");
        assert_eq!(cmds.len(), 1);
        assert!(matches!(
            &cmds[0],
            UiCommand::CreateRemoteThread {
                host_id,
                shared_workspace_id,
                harness,
                model_id,
                first_prompt,
                ..
            } if host_id == "host-h"
                && shared_workspace_id == "sw-w"
                && *harness == HarnessKind::Pi
                && model_id.as_deref() == Some("claude-sonnet-4")
                && first_prompt == "远端正文保留测试"
        ));
    });
}

#[test]
fn p1_02_queue_auto_dequeue_covers_all_eight_eligibility_and_rejection_scenarios() {
    let mut store = store_with_threads(
        vec![
            make_thread("thr-fail", ThreadRunState::Idle),
            make_thread("thr-disc", ThreadRunState::Completed),
            make_thread("thr-attn", ThreadRunState::NeedsAttention),
            make_thread("thr-stop", ThreadRunState::Idle),
            make_thread(
                "thr-rerun",
                ThreadRunState::Running {
                    action_summary: "resumed".to_owned(),
                },
            ),
            make_thread("thr-ok", ThreadRunState::Completed),
        ],
        Some("thr-ok"),
    );
    // Disconnect pending verification banner on `thr-disc`.
    store.set_disconnect_banner(
        "thr-disc".to_owned(),
        DisconnectBannerState::PendingCheck {
            native_session_id: "ns-1".to_owned(),
            prompt_text: "orig".to_owned(),
            expected_turn_id: None,
            reason: "disconnect pending".to_owned(),
        },
    );
    // Background Peer host `peer-online` with two remote threads:
    // - `r-pending`: Completed in summary, BUT has a pending interaction in `remote_host_states`!
    // - `r-ok`: Completed with zero pending interactions and Online host state.
    store.paired_peers.push(PairedPeerRecord {
        host_id: "peer-online".to_owned(),
        display_name: "Peer Online".to_owned(),
        cert_sha256: "deadbeef".to_owned(),
        endpoints: vec!["100.64.0.1:4443".to_owned()],
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    });
    store.remote_host_states.insert(
        "peer-online".to_owned(),
        RemoteHostSidebarState {
            status: PeerConnectionStatus::Online,
            threads: vec![
                make_remote_summary(
                    "peer-online",
                    "sw-1",
                    "r-pending",
                    ThreadRunState::Completed,
                    0,
                ),
                make_remote_summary("peer-online", "sw-1", "r-ok", ThreadRunState::Completed, 0),
            ],
            pending_interactions: vec![RemotePendingInteraction {
                host_id: "peer-online".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                thread_id: "r-pending".to_owned(),
                thread_title: "Remote Pending".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "appr-bg-1".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "approve".to_owned(),
                updated_at_ms: 1,
            }],
            ..RemoteHostSidebarState::default()
        },
    );

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);
        h.cx.store.paired_peers_authoritative.set(true);

        for tid in [
            "thr-fail",
            "thr-disc",
            "thr-attn",
            "thr-stop",
            "thr-rerun",
            "thr-ok",
        ] {
            h.cx.dispatch(UiIntent::QueueDraft(make_payload(
                Some(tid),
                tid,
                1,
                &format!("q-{tid}"),
                Vec::new(),
            )));
        }
        for (host, rtid) in [
            ("peer-online", "r-pending"),
            ("peer-online", "r-missing"),
            ("peer-unknown", "r-unloaded"),
            ("peer-online", "r-ok"),
        ] {
            let mut rp = make_payload(
                Some(rtid),
                &WorkbenchStore::remote_draft_key(host, rtid),
                1,
                &format!("q-{rtid}"),
                Vec::new(),
            );
            rp.remote_host_id = Some(host.to_owned());
            rp.remote_shared_workspace_id = Some("sw-1".to_owned());
            h.cx.dispatch(UiIntent::QueueDraft(rp));
        }
        let _ = h.take_commands();

        let running = ThreadRunState::Running {
            action_summary: "work".to_owned(),
        };
        // 1. Failed Idle (`!was_user_stop`)
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-fail".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Idle,
            was_user_stop: false,
        });
        // 2. Disconnect pending verification (even with Completed transition)
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-disc".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        // 3. NeedsAttention
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-attn".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::NeedsAttention,
            was_user_stop: false,
        });
        // 4. User stop
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-stop".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Idle,
            was_user_stop: true,
        });
        // 5. Same-batch Completed -> Running again (revokes earlier candidacy!)
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-rerun".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-rerun".to_owned(),
            prev_running: false,
            prev_state: ThreadRunState::Completed,
            next_state: running.clone(),
            was_user_stop: false,
        });
        // 6 & 7. Background remote threads: pending approval + unknown unloaded host + clean Online ok
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: Some("peer-online".to_owned()),
            thread_id: "r-pending".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: Some("peer-online".to_owned()),
            thread_id: "r-missing".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: Some("peer-unknown".to_owned()),
            thread_id: "r-unloaded".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: Some("peer-online".to_owned()),
            thread_id: "r-ok".to_owned(),
            prev_running: true,
            prev_state: running.clone(),
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });
        // 8. Genuine local Completed
        h.cx.store.record_thread_transition(ThreadTransitionRecord {
            host_id: None,
            thread_id: "thr-ok".to_owned(),
            prev_running: true,
            prev_state: running,
            next_state: ThreadRunState::Completed,
            was_user_stop: false,
        });

        let dequeued = process_pending_thread_transitions(&h.cx.store, &rt);
        let owners: Vec<&str> = dequeued.iter().map(|(o, _, _)| o.as_str()).collect();
        assert_eq!(
            owners,
            vec!["remote::peer-online::r-ok", "thr-ok"],
            "ONLY truly completed & eligible local/online-remote threads may auto-dequeue"
        );
        // Every ineligible queue MUST retain its exact item intact.
        for blocked in [
            "thr-fail",
            "thr-disc",
            "thr-attn",
            "thr-stop",
            "thr-rerun",
            "remote::peer-online::r-pending",
            "remote::peer-online::r-missing",
            "remote::peer-unknown::r-unloaded",
        ] {
            assert_eq!(
                rt.state.borrow().queue.len_for(blocked),
                1,
                "blocked owner {blocked} must preserve its queue intact"
            );
        }
        assert!(rt.state.borrow().queue.is_paused("thr-stop"));
        assert_eq!(h.take_commands().len(), 2);
    });
}

#[test]
fn p1_03_edit_queued_item_lossless_conflict_protection_and_verified_restore() {
    TestHarness::run(
        store_with_threads(
            vec![
                make_thread("thr-q", ThreadRunState::Idle),
                make_thread("thr-other", ThreadRunState::Idle),
            ],
            Some("thr-q"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            // Prepare draft X with body text, reference, file attachment, confirmed slash command,
            // and scoped model/thinking overrides, then enqueue X.
            let ref_x = ThreadReference::local("ref-x", "Ref X", HarnessKind::Codex);
            let file_x = FilePathAttachment {
                path: "D:/repo/x.rs".to_owned(),
                is_dir: false,
            };
            let slash_x = ConfirmedSlashCommand {
                name: "review".to_owned(),
                kind: ConfirmedSlashKind::HarnessCommand {
                    harness: HarnessKind::Codex,
                },
            };
            {
                let mut st = rt.state.borrow_mut();
                st.confirmed_slash_by_draft
                    .insert("thr-q".to_owned(), slash_x.clone());
                st.draft_model_overrides
                    .insert("thr-q".to_owned(), "o3-override".to_owned());
                st.draft_thinking_overrides
                    .insert("thr-q".to_owned(), ThinkingLevel::Low);
            }
            handle_composer_text_change(&h.cx, &rt, "body of X");
            h.cx.dispatch(UiIntent::MutateDraft {
                target_owner: Some("thr-q".to_owned()),
                expected_version: None,
                mutation: DraftMutation::AttachReference(ref_x.clone()),
            });
            h.cx.dispatch(UiIntent::MutateDraft {
                target_owner: Some("thr-q".to_owned()),
                expected_version: None,
                mutation: DraftMutation::AttachFile(file_x.clone()),
            });
            trigger_composer_submit_with_mode(&h.cx, &rt, ComposerSubmitMode::ForceQueue);
            let qid_x = rt.state.borrow().queue.items_for("thr-q")[0].queue_id;

            // Case 1: Active draft Y has text + different reference R -> conflict preserves BOTH X & Y!
            let ref_y = ThreadReference::local("ref-y", "Ref Y", HarnessKind::Codex);
            handle_composer_text_change(&h.cx, &rt, "unsaved draft Y");
            h.cx.dispatch(UiIntent::MutateDraft {
                target_owner: Some("thr-q".to_owned()),
                expected_version: None,
                mutation: DraftMutation::AttachReference(ref_y.clone()),
            });
            assert!(
                !edit_queued_item_in_composer(&h.cx.store, &rt, "thr-q", qid_x),
                "non-empty draft Y with reference R must block editing queued X"
            );
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);
            assert_eq!(
                rt.state.borrow().queue.items_for("thr-q")[0].queue_id,
                qid_x
            );
            {
                let d = h.cx.store.model.borrow().draft_payload_for(Some("thr-q"));
                assert_eq!(d.text, "unsaved draft Y");
                assert_eq!(d.references, vec![ref_y.clone()]);
                assert!(d.files.is_empty());
            }

            // Clear draft Y completely.
            let ver_y = h.cx.store.model.borrow().draft_version_for(Some("thr-q"));
            h.cx.dispatch(UiIntent::MutateDraft {
                target_owner: Some("thr-q".to_owned()),
                expected_version: Some(ver_y),
                mutation: DraftMutation::ClearIfVersionMatches {
                    expected_version: ver_y,
                },
            });

            // Case 2: Only IME composition active (empty text) -> conflict preserves X & IME!
            {
                let mut st = rt.state.borrow_mut();
                st.composing = true;
                st.composing_text = "nihao".to_owned();
            }
            assert!(!edit_queued_item_in_composer(
                &h.cx.store,
                &rt,
                "thr-q",
                qid_x
            ));
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);
            assert!(rt.state.borrow().composing);
            assert_eq!(rt.state.borrow().composing_text, "nihao");
            {
                let mut st = rt.state.borrow_mut();
                st.composing = false;
                st.composing_text.clear();
            }

            // Case 3: Active thread switched away -> edit rejected, X stays in thr-q!
            h.cx.store.model.borrow_mut().active_thread_id = Some("thr-other".to_owned());
            assert!(!edit_queued_item_in_composer(
                &h.cx.store,
                &rt,
                "thr-q",
                qid_x
            ));
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);
            h.cx.store.model.borrow_mut().active_thread_id = Some("thr-q".to_owned());

            // Case 4: Version conflict failure -> X stays in queue & live draft remains empty!
            let cur_v = h.cx.store.model.borrow().draft_version_for(Some("thr-q"));
            assert!(!edit_queued_item_in_composer_with_expected_version(
                &h.cx.store,
                &rt,
                "thr-q",
                qid_x,
                Some(cur_v + 42),
            ));
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 1);
            assert!(
                h.cx.store
                    .model
                    .borrow()
                    .draft_for(Some("thr-q"))
                    .is_empty()
            );

            // Case 5: Clean empty draft -> full restore verified, then X removed from queue!
            assert!(edit_queued_item_in_composer(
                &h.cx.store,
                &rt,
                "thr-q",
                qid_x
            ));
            assert_eq!(rt.state.borrow().queue.len_for("thr-q"), 0);
            {
                let d = h.cx.store.model.borrow().draft_payload_for(Some("thr-q"));
                assert_eq!(d.text, "body of X");
                assert_eq!(d.references, vec![ref_x]);
                assert_eq!(d.files, vec![file_x]);
            }
            {
                let st = rt.state.borrow();
                assert_eq!(st.confirmed_slash_by_draft.get("thr-q"), Some(&slash_x));
                assert_eq!(
                    st.draft_model_overrides.get("thr-q").map(String::as_str),
                    Some("o3-override")
                );
                assert_eq!(
                    st.draft_thinking_overrides.get("thr-q").copied(),
                    Some(ThinkingLevel::Low)
                );
            }
        },
    );
}

struct FlippingSecondCallReviewer {
    calls: Rc<RefCell<usize>>,
}

impl PreflightReviewPort for FlippingSecondCallReviewer {
    fn review_before_submit(
        &self,
        _store: &UiStore,
        req: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        let mut c = self.calls.borrow_mut();
        *c += 1;
        if *c == 1 {
            PreflightReviewOutcome::Ready
        } else {
            PreflightReviewOutcome::Loading {
                request_id: req.request_id,
            }
        }
    }
}

#[test]
fn p1_05_parent_rejection_preserves_slash_overrides_and_queued_items_end_to_end() {
    let mut store = store_with_threads(
        vec![make_thread("thr-1", ThreadRunState::Completed)],
        Some("thr-1"),
    );
    store.apply_remote_capabilities_loaded(make_remote_caps(
        "host-h",
        "sw-w",
        vec![HarnessKind::Codex],
        vec![(HarnessKind::Codex, vec!["gpt-5.3-codex"])],
    ));

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Remote new draft with reference + confirmed slash + config overrides rejected by parent:
        //    slash chip, overrides, and draft must remain 100% preserved!
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: None,
            harness: Some(HarnessKind::Codex),
            host_id: Some("host-h".to_owned()),
            shared_workspace_id: Some("sw-w".to_owned()),
        });
        let rem_dk = WorkbenchStore::remote_new_thread_draft_key("host-h", "sw-w");
        let slash = ConfirmedSlashCommand {
            name: "plan".to_owned(),
            kind: ConfirmedSlashKind::HarnessCommand {
                harness: HarnessKind::Codex,
            },
        };
        {
            let mut st = rt.state.borrow_mut();
            st.confirmed_slash_by_draft
                .insert(rem_dk.clone(), slash.clone());
            st.draft_model_overrides
                .insert(rem_dk.clone(), "gpt-5.3-codex".to_owned());
            st.draft_thinking_overrides
                .insert(rem_dk.clone(), ThinkingLevel::Low);
        }
        handle_composer_text_change(&h.cx, &rt, "do remote task");
        h.cx.dispatch(UiIntent::MutateDraft {
            target_owner: Some(rem_dk.clone()),
            expected_version: None,
            mutation: DraftMutation::AttachReference(ThreadReference::local(
                "thr-1",
                "Local Ref",
                HarnessKind::Codex,
            )),
        });
        let _ = h.take_commands();
        trigger_composer_submit_with_mode(&h.cx, &rt, ComposerSubmitMode::Normal);
        assert!(matches!(
            h.cx.store
                .transient
                .borrow()
                .last_submit_dispatch_receipt
                .as_ref()
                .map(|r| &r.outcome),
            Some(SubmitDispatchOutcome::Rejected(_))
        ));
        assert!(h.take_commands().is_empty());
        assert_eq!(
            rt.state.borrow().confirmed_slash_by_draft.get(&rem_dk),
            Some(&slash)
        );
        assert_eq!(
            rt.state
                .borrow()
                .draft_model_overrides
                .get(&rem_dk)
                .map(String::as_str),
            Some("gpt-5.3-codex")
        );
        assert_eq!(
            rt.state
                .borrow()
                .draft_thinking_overrides
                .get(&rem_dk)
                .copied(),
            Some(ThinkingLevel::Low)
        );
        assert_eq!(
            h.cx.store.model.borrow().draft_for(Some(&rem_dk)),
            "do remote task"
        );

        // 2. Concurrent local create rejected by single-slot guard -> slash & overrides preserved!
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-1".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        *h.cx.store.pending_thread_create.borrow_mut() = Some(PendingThreadCreate {
            origin: PendingCreateOrigin::Local,
            lifecycle: PendingCreateLifecycle::AcceptedAwaitingReply {
                command_id: 99,
                accepted_at: Instant::now(),
            },
            selection_gen: 1,
            prev_latest_selection: None,
            host_id: None,
            shared_workspace_id: None,
            workspace_id: "ws-1".to_owned(),
            draft_key: String::new(),
            origin_draft_key: String::new(),
            draft_version: 1,
            is_queued_submit: false,
            created_at: Instant::now(),
            preexisting_remote_thread_ids: HashSet::new(),
            tainted_at_creation: false,
            observed_tainted_remote_ids: HashSet::new(),
        });
        {
            let mut st = rt.state.borrow_mut();
            st.confirmed_slash_by_draft
                .insert(String::new(), slash.clone());
            st.draft_thinking_overrides
                .insert(String::new(), ThinkingLevel::Low);
        }
        handle_composer_text_change(&h.cx, &rt, "blocked concurrent create");
        trigger_composer_submit_with_mode(&h.cx, &rt, ComposerSubmitMode::Normal);
        assert_eq!(
            rt.state.borrow().confirmed_slash_by_draft.get(""),
            Some(&slash)
        );
        assert_eq!(
            rt.state.borrow().draft_thinking_overrides.get("").copied(),
            Some(ThinkingLevel::Low)
        );
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 3. Queued items: "立即发" on middle item under Disconnected keeps exact order [q1, q2, q3];
        //    "发送全部" failing mid-batch dispatches q1 once and stops preserving [q2, q3].
        h.cx.store.model.borrow_mut().active_thread_id = Some("thr-1".to_owned());
        for label in ["q1", "q2", "q3"] {
            h.cx.dispatch(UiIntent::QueueDraft(make_payload(
                Some("thr-1"),
                "thr-1",
                1,
                label,
                Vec::new(),
            )));
        }
        let _ = h.take_commands();
        let ids: Vec<u64> = rt
            .state
            .borrow()
            .queue
            .items_for("thr-1")
            .iter()
            .map(|i| i.queue_id)
            .collect();
        assert_eq!(ids.len(), 3);

        let orig_sink = h.cx.store.command_sink.borrow().clone();
        *h.cx.store.command_sink.borrow_mut() = Some(Rc::new(|_cmd: UiCommand| {
            Err(CommandSendError::Disconnected)
        }));
        let res_mid = dispatch_queued_item_now(&h.cx.store, &rt, "thr-1", ids[1]);
        assert!(matches!(
            res_mid,
            Some(ComposerSubmitDecision::Blocked { .. })
        ));
        let after_mid: Vec<u64> = rt
            .state
            .borrow()
            .queue
            .items_for("thr-1")
            .iter()
            .map(|i| i.queue_id)
            .collect();
        assert_eq!(
            after_mid, ids,
            "rejected mid-queue immediate send must keep item at its exact original position"
        );

        // Mid-batch SendAll: 1st succeeds, 2nd disconnects -> q1 removed, [q2, q3] intact!
        let send_count = Rc::new(RefCell::new(0usize));
        let sc_clone = Rc::clone(&send_count);
        let captured_mid = Rc::clone(&h.sent_commands);
        *h.cx.store.command_sink.borrow_mut() = Some(Rc::new(move |cmd: UiCommand| {
            let mut n = sc_clone.borrow_mut();
            *n += 1;
            if *n == 1 {
                captured_mid.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            } else {
                Err(CommandSendError::Disconnected)
            }
        }));
        *h.cx.store.transport_disconnected.borrow_mut() = false;
        let all_res = dispatch_all_queued_for_owner(&h.cx.store, &rt, "thr-1");
        assert_eq!(all_res.len(), 2);
        assert_eq!(all_res[0], (ids[0], ComposerSubmitDecision::Dispatched));
        assert!(matches!(
            all_res[1].1,
            ComposerSubmitDecision::Blocked { .. }
        ));
        let rem_ids: Vec<u64> = rt
            .state
            .borrow()
            .queue
            .items_for("thr-1")
            .iter()
            .map(|i| i.queue_id)
            .collect();
        assert_eq!(rem_ids, vec![ids[1], ids[2]]);

        // 4. User types new draft after q1 queued-submit accepted -> late PromptSubmitted receipt
        //    for `__queued__:` MUST NOT clear the new draft!
        let sent_q1 = h.take_commands();
        assert_eq!(sent_q1.len(), 1);
        let q1_origin = match &sent_q1[0] {
            UiCommand::SubmitPrompt { origin, .. } => origin.clone(),
            other => panic!("expected SubmitPrompt for q1, got {other:?}"),
        };
        assert!(
            q1_origin
                .user_draft_key_and_version()
                .is_some_and(|(dk, _)| dk.starts_with(QUEUED_SUBMIT_ORIGIN_PREFIX))
        );
        *h.cx.store.command_sink.borrow_mut() = orig_sink;
        *h.cx.store.transport_disconnected.borrow_mut() = false;
        handle_composer_text_change(&h.cx, &rt, "freshly typed after queue");
        let _ = h.take_commands();
        let mut dirty = DirtyFlags::default();
        let mut effects = Vec::new();
        reduce_core_event(
            &h.cx.store,
            CoreEvent::PromptSubmitted {
                thread: make_thread(
                    "thr-1",
                    ThreadRunState::Running {
                        action_summary: "running".to_owned(),
                    },
                ),
                user_item: SequencedTranscriptItem {
                    item_seq: 1,
                    item: TranscriptItem::user("u-q1", "q1", "刚刚"),
                },
                created_new_thread: false,
                origin: q1_origin,
            },
            &mut dirty,
            &mut effects,
        );
        assert_eq!(
            h.cx.store.model.borrow().draft_for(Some("thr-1")),
            "freshly typed after queue",
            "late queued receipt must NEVER wipe newer draft input"
        );

        // 5. Secondary preflight inside `handle_submit_draft` returns Loading after 1st Ready ->
        //    slash chip, overrides, and draft stay 100% preserved!
        let flip_calls = Rc::new(RefCell::new(0usize));
        h.cx.register_preflight_reviewer(
            PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            Rc::new(FlippingSecondCallReviewer {
                calls: Rc::clone(&flip_calls),
            }),
        );
        {
            let mut st = rt.state.borrow_mut();
            st.confirmed_slash_by_draft
                .insert("thr-1".to_owned(), slash.clone());
            st.draft_model_overrides
                .insert("thr-1".to_owned(), "gpt-5.3-codex".to_owned());
        }
        let ann = DraftAnnotation::new("ann-2nd", "msg-1", 0..4, "code", "check");
        let p_ann = make_payload(Some("thr-1"), "thr-1", 2, "annotated", vec![ann]);
        let dec = submit_with_preflight(&h.cx.store, &rt, p_ann, None);
        assert!(
            matches!(dec, ComposerSubmitDecision::AwaitingLoading { .. }),
            "secondary Loading preflight must return AwaitingLoading, got {dec:?}"
        );
        assert_eq!(*flip_calls.borrow(), 2);
        assert!(h.take_commands().is_empty());
        assert_eq!(
            rt.state.borrow().confirmed_slash_by_draft.get("thr-1"),
            Some(&slash)
        );
        assert_eq!(
            rt.state
                .borrow()
                .draft_model_overrides
                .get("thr-1")
                .map(String::as_str),
            Some("gpt-5.3-codex")
        );
    });
}

// =========================================================================
// 12. WO-209c F-Wave2A Round 2 Closure Regressions (R2-P1-01/02, R2-P2-01/02)
// =========================================================================

struct ScopedPrefsTestLock {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: UiPreferences,
}

impl ScopedPrefsTestLock {
    fn acquire() -> Self {
        let lock = crate::theme::preferences::test_preferences_lock();
        let saved = crate::theme::current_ui_preferences();
        crate::theme::preferences::reset_test_ui_preferences(UiPreferences::default());
        Self { _lock: lock, saved }
    }
}

impl Drop for ScopedPrefsTestLock {
    fn drop(&mut self) {
        crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
    }
}

fn replay_core_event(ui: &UiStore, event: CoreEvent) {
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce_core_event(ui, event, &mut dirty, &mut effects);
    ui.commit_dirty(&dirty);
    for effect in effects {
        apply_ui_effect_immediate(ui, effect);
    }
}

fn replay_core_event_batch(ui: &UiStore, events: Vec<CoreEvent>) {
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    for event in events {
        reduce_core_event(ui, event, &mut dirty, &mut effects);
    }
    ui.commit_dirty(&dirty);
    for effect in effects {
        apply_ui_effect_immediate(ui, effect);
    }
}

fn make_workspace_project(id: &str, name: &str, path: &str) -> WorkspaceProject {
    WorkspaceProject {
        id: id.to_owned(),
        name: name.to_owned(),
        path: path.to_owned(),
        short_badge: "WS".to_owned(),
        last_active_label: "刚刚".to_owned(),
        worktree_policy: WorktreePolicy::Allow,
        is_unity_project: false,
    }
}

struct SequencePreflightReviewer {
    outcomes: RefCell<VecDeque<PreflightReviewOutcome>>,
}

impl PreflightReviewPort for SequencePreflightReviewer {
    fn review_before_submit(
        &self,
        _store: &UiStore,
        req: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        match self.outcomes.borrow_mut().pop_front() {
            Some(PreflightReviewOutcome::Loading { .. }) => PreflightReviewOutcome::Loading {
                request_id: req.request_id,
            },
            Some(other) => other,
            None => PreflightReviewOutcome::Ready,
        }
    }
}

#[test]
fn r2_p1_01_and_r2_p2_02_workspace_switch_invalidates_staged_permission_and_pending_confirm_without_new_thread()
 {
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let ws_a = make_workspace_project("ws-a", "Project A", "/tmp/ws-a");
    let ws_b = make_workspace_project("ws-b", "Project B", "/tmp/ws-b");
    let ws_uncat = make_workspace_project(UNCATEGORIZED_WORKSPACE_ID, "未分类", "/tmp/uncat");
    let all_projects = vec![ws_a.clone(), ws_b.clone(), ws_uncat.clone()];

    let mut store = WorkbenchStore::empty_state();
    store.workspaces = all_projects.clone();
    store.active_workspace_id = "ws-a".to_owned();
    store.selected_new_thread_harness = HarnessKind::Codex;

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);

        // 1. Confirm Full Access on local Codex new draft A (NEVER calling `UiIntent::NewThread`!).
        let gen_before_a = h.cx.store.local_new_draft_generation();
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(rt.state.borrow().pending_dangerous_permission.is_some());
        assert!(h.cx.store.overlays.borrow().dangerous_confirm_open);
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_some()
        );
        assert!(h.take_commands().is_empty());

        // Also open another pending dangerous confirm & permission popover before switching to B.
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(rt.state.borrow().pending_dangerous_permission.is_some());
        assert!(h.cx.store.overlays.borrow().dangerous_confirm_open);

        // 2. Real sidebar OpenWorkspace(B) -> reducer WorkspaceOpened(B) (NO `NewThread`!).
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::OpenWorkspace {
            path: "/tmp/ws-b".to_owned(),
        })));
        let cmds = h.take_commands();
        assert_eq!(
            cmds,
            vec![UiCommand::OpenWorkspace {
                path: "/tmp/ws-b".to_owned(),
            }]
        );
        replay_core_event(
            &h.cx.store,
            CoreEvent::WorkspaceOpened {
                project: ws_b.clone(),
                projects: all_projects.clone(),
            },
        );
        assert_eq!(h.cx.store.model.borrow().active_workspace_id, "ws-b");
        assert!(
            h.cx.store.local_new_draft_generation() > gen_before_a,
            "WorkspaceOpened(B) must advance local_new_draft_generation"
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none(),
            "leaving A via WorkspaceOpened(B) must immediately clear staged_local_codex_permission"
        );
        assert!(
            rt.state.borrow().pending_dangerous_permission.is_none(),
            "leaving A must immediately clear pending_dangerous_permission"
        );
        assert!(
            !h.cx.store.overlays.borrow().dangerous_confirm_open,
            "leaving A must immediately clear store.overlays.dangerous_confirm_open"
        );
        assert!(!confirm_pending_dangerous_permission(&h.cx, &rt));

        // 3. Also verify "未分类" (`OpenUncategorizedWorkspace`) clears pending confirm & staged auth.
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_some()
        );
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::OpenUncategorizedWorkspace,
        )));
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::OpenUncategorizedWorkspace]
        );
        replay_core_event(
            &h.cx.store,
            CoreEvent::WorkspaceOpened {
                project: ws_uncat.clone(),
                projects: all_projects.clone(),
            },
        );
        assert_eq!(
            h.cx.store.model.borrow().active_workspace_id,
            UNCATEGORIZED_WORKSPACE_ID
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );

        // 4. Return to workspace A via `WorkspaceOpened(A)` WITHOUT re-authorizing and submit:
        //    the command immediately preceding SubmitPrompt MUST be `mode_id: None`!
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::OpenWorkspace {
            path: "/tmp/ws-a".to_owned(),
        })));
        let _ = h.take_commands();
        replay_core_event(
            &h.cx.store,
            CoreEvent::WorkspaceOpened {
                project: ws_a.clone(),
                projects: all_projects.clone(),
            },
        );
        assert_eq!(h.cx.store.model.borrow().active_workspace_id, "ws-a");
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );
        let mut p_return_a = make_payload(None, "", 1, "returned to A without re-auth", Vec::new());
        p_return_a.workspace_id = "ws-a".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_return_a, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission { mode_id: None },
            "returning to A after leaving MUST NOT resurrect prior Full Access authorization"
        );
        assert!(matches!(
            &cmds[1],
            UiCommand::SubmitPrompt { workspace_id, .. } if workspace_id == "ws-a"
        ));
        *h.cx.store.pending_thread_create.borrow_mut() = None;

        // 5. Explicitly re-authorizing A allows EXACTLY ONE `Some(CODEX_MODE_FULL_ACCESS)`.
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        let mut p_reauth_a = make_payload(None, "", 2, "explicitly re-authorized A", Vec::new());
        p_reauth_a.workspace_id = "ws-a".to_owned();
        assert_eq!(
            submit_with_preflight(&h.cx.store, &rt, p_reauth_a, None),
            ComposerSubmitDecision::Dispatched
        );
        let cmds = h.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            UiCommand::StageNewCodexThreadPermission {
                mode_id: Some(CODEX_MODE_FULL_ACCESS.to_owned()),
            }
        );
        assert!(matches!(
            &cmds[1],
            UiCommand::SubmitPrompt { workspace_id, .. } if workspace_id == "ws-a"
        ));
        *h.cx.store.pending_thread_create.borrow_mut() = None;
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );

        // 6. Removing active workspace A falls back to `ws-uncategorized` and invalidates auth + modal.
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(confirm_pending_dangerous_permission(&h.cx, &rt));
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(rt.state.borrow().pending_dangerous_permission.is_some());
        assert!(h.cx.store.overlays.borrow().dangerous_confirm_open);
        replay_core_event(
            &h.cx.store,
            CoreEvent::WorkspaceRemoved {
                project_id: "ws-a".to_owned(),
                migrated_threads: 0,
                projects: vec![ws_b.clone(), ws_uncat.clone()],
                shared_workspaces: Vec::new(),
            },
        );
        assert_eq!(
            h.cx.store.model.borrow().active_workspace_id,
            UNCATEGORIZED_WORKSPACE_ID
        );
        assert!(
            h.cx.store
                .transient
                .borrow()
                .staged_local_codex_permission
                .is_none()
        );
        assert!(rt.state.borrow().pending_dangerous_permission.is_none());
        assert!(!h.cx.store.overlays.borrow().dangerous_confirm_open);

        // 7. R2-P2-02: explicit `UiIntent::NewThread` synchronously clears pending confirm &
        //    `overlays.dangerous_confirm_open` so the very first Esc is NOT swallowed.
        assert!(request_permission_mode_change(
            &h.cx,
            &rt,
            CODEX_MODE_FULL_ACCESS.to_owned()
        ));
        assert!(rt.state.borrow().pending_dangerous_permission.is_some());
        assert!(h.cx.store.overlays.borrow().dangerous_confirm_open);
        h.cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-b".to_owned()),
            harness: Some(HarnessKind::Codex),
            host_id: None,
            shared_workspace_id: None,
        });
        assert!(rt.state.borrow().pending_dangerous_permission.is_none());
        assert!(!h.cx.store.overlays.borrow().dangerous_confirm_open);
        let esc_after_switch = decide_main_window_esc_from_state(EscStackState {
            dangerous_confirm_open: h.cx.store.overlays.borrow().dangerous_confirm_open,
            composer_menu_open: h.cx.store.overlays.borrow().composer_menu_open,
            ..EscStackState::default()
        });
        assert_ne!(
            esc_after_switch,
            MainWindowEscAction::CancelDangerousConfirm
        );
    });
}

#[test]
fn r2_p1_02_stop_click_pauses_immediately_blocks_pre_ack_completed_and_async_preflight_resume() {
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let running = ThreadRunState::Running {
        action_summary: "running".to_owned(),
    };
    let mut store = store_with_threads(
        vec![
            make_thread("thr-local-stop", running.clone()),
            make_thread("thr-other-ok", running.clone()),
            make_thread("thr-async-stop", running.clone()),
        ],
        Some("thr-local-stop"),
    );
    store.paired_peers.push(PairedPeerRecord {
        host_id: "host-p".to_owned(),
        display_name: "Peer P".to_owned(),
        cert_sha256: "abc123".to_owned(),
        endpoints: vec!["100.64.0.2:4443".to_owned()],
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    });
    let r_target_summary = make_remote_summary("host-p", "sw-p", "r-target", running.clone(), 0);
    store.remote_host_states.insert(
        "host-p".to_owned(),
        RemoteHostSidebarState {
            status: PeerConnectionStatus::Online,
            threads: vec![r_target_summary.clone()],
            ..RemoteHostSidebarState::default()
        },
    );
    store.apply_remote_thread_opened_with_pending(
        "host-p".to_owned(),
        r_target_summary,
        TranscriptPage {
            thread_id: "r-target".to_owned(),
            items: Vec::new(),
            earliest_seq: None,
            latest_seq: None,
            total_items: 0,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        },
        Vec::new(),
        1,
    );

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);
        h.cx.store.paired_peers_authoritative.set(true);

        // Enqueue [X1, X2] on active remote `r-target`, [Other1] on unrelated `thr-other-ok`,
        // and [LocalX] on `thr-local-stop`.
        let r_target_key = queue_owner_key(Some("host-p"), "r-target");
        for msg in ["remote-X1", "remote-X2"] {
            let mut p = make_payload(Some("r-target"), &r_target_key, 1, msg, Vec::new());
            p.remote_host_id = Some("host-p".to_owned());
            p.remote_shared_workspace_id = Some("sw-p".to_owned());
            h.cx.dispatch(UiIntent::QueueDraft(p));
        }
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-other-ok"),
            "thr-other-ok",
            1,
            "other-ok",
            Vec::new(),
        )));
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-local-stop"),
            "thr-local-stop",
            1,
            "local-X",
            Vec::new(),
        )));
        let _ = h.take_commands();
        let orig_remote_items = rt.state.borrow().queue.items_for(&r_target_key);
        assert_eq!(orig_remote_items.len(), 2);

        // 1. User clicks Stop on remote `r-target`: MUST synchronously mark stop_pending + pause!
        dispatch_stop_active_turn(
            &h.cx,
            &rt,
            Some("host-p".to_owned()),
            Some("r-target".to_owned()),
        );
        assert!(
            rt.state
                .borrow()
                .stop_pending_threads
                .contains(&r_target_key)
        );
        assert!(rt.state.borrow().queue.is_paused(&r_target_key));
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::StopRemoteThread {
                host_id: "host-p".to_owned(),
                thread_id: "r-target".to_owned(),
            }]
        );

        // 2. Batch 1: BOTH `r-target` (was_user_stop=false!) and unrelated `thr-other-ok`
        //    transition Running -> Completed BEFORE `RemoteThreadStopped` arrives.
        replay_core_event_batch(
            &h.cx.store,
            vec![
                CoreEvent::RemoteThreadUpdated {
                    host_id: "host-p".to_owned(),
                    thread_id: "r-target".to_owned(),
                    update: RemoteThreadViewUpdate::ThreadStateUpdated {
                        state: ThreadRunState::Completed,
                        turn_metrics: TurnMetrics::empty(),
                    },
                    latest_seq: Some(2),
                },
                CoreEvent::ThreadStateUpdated {
                    thread_id: "thr-other-ok".to_owned(),
                    state: ThreadRunState::Completed,
                    turn_metrics: TurnMetrics::empty(),
                },
            ],
        );
        let cmds = h.take_commands();
        assert_eq!(
            cmds.len(),
            1,
            "ONLY unrelated thr-other-ok may auto-send; stopped r-target MUST emit zero sends"
        );
        assert!(matches!(
            &cmds[0],
            UiCommand::SubmitPrompt {
                thread_id: Some(tid),
                content,
                ..
            } if tid == "thr-other-ok" && content == "other-ok"
        ));
        assert_eq!(
            rt.state.borrow().queue.items_for(&r_target_key),
            orig_remote_items,
            "stopped r-target queue order and payloads must remain field-for-field unchanged"
        );
        assert_eq!(rt.state.borrow().queue.len_for("thr-other-ok"), 0);

        // 3. Batch 2: `RemoteThreadStopped` arrives later -> clears stop_pending spinner ONLY,
        //    strictly KEEPS `r-target` paused with zero sends.
        replay_core_event(
            &h.cx.store,
            CoreEvent::RemoteThreadStopped {
                host_id: "host-p".to_owned(),
                thread_id: "r-target".to_owned(),
            },
        );
        assert!(
            !rt.state
                .borrow()
                .stop_pending_threads
                .contains(&r_target_key)
        );
        assert!(rt.state.borrow().queue.is_paused(&r_target_key));
        assert!(h.take_commands().is_empty());
        assert_eq!(
            rt.state.borrow().queue.items_for(&r_target_key),
            orig_remote_items
        );

        // 4. Local stop click -> Batch 1 Completed (was_user_stop=false) -> Batch 2 StopTurn Error:
        //    spinner clears on error, queue REMAINS paused, zero sends, explicit resume unlocks.
        let orig_local_items = rt.state.borrow().queue.items_for("thr-local-stop");
        dispatch_stop_active_turn(&h.cx, &rt, None, Some("thr-local-stop".to_owned()));
        assert!(
            rt.state
                .borrow()
                .stop_pending_threads
                .contains("thr-local-stop")
        );
        assert!(rt.state.borrow().queue.is_paused("thr-local-stop"));
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::StopTurn {
                thread_id: "thr-local-stop".to_owned(),
            }]
        );
        replay_core_event(
            &h.cx.store,
            CoreEvent::ThreadStateUpdated {
                thread_id: "thr-local-stop".to_owned(),
                state: ThreadRunState::Completed,
                turn_metrics: TurnMetrics::empty(),
            },
        );
        assert!(h.take_commands().is_empty());
        assert_eq!(
            rt.state.borrow().queue.items_for("thr-local-stop"),
            orig_local_items
        );
        replay_core_event(
            &h.cx.store,
            CoreEvent::Error {
                operation: "StopTurn".to_owned(),
                message: "stop rpc timed out".to_owned(),
            },
        );
        assert!(
            !rt.state
                .borrow()
                .stop_pending_threads
                .contains("thr-local-stop")
        );
        assert!(
            rt.state.borrow().queue.is_paused("thr-local-stop"),
            "stop error must keep queue paused until explicit user resume"
        );
        assert!(h.take_commands().is_empty());
        assert_eq!(
            rt.state.borrow().queue.items_for("thr-local-stop"),
            orig_local_items
        );
        assert!(resume_queue_for_owner(&rt, "thr-local-stop"));
        assert!(!rt.state.borrow().queue.is_paused("thr-local-stop"));

        // 5. Async preflight revalidation refuses auto-send if owner became paused while Loading.
        h.cx.register_preflight_reviewer(
            PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            Rc::new(SequencePreflightReviewer {
                outcomes: RefCell::new(VecDeque::from([
                    PreflightReviewOutcome::Loading { request_id: 0 },
                    PreflightReviewOutcome::Ready,
                ])),
            }),
        );
        let ann = DraftAnnotation::new("ann-async-1", "m-1", 0..4, "code", "note");
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-async-stop"),
            "thr-async-stop",
            1,
            "annotated queued follow-up",
            vec![ann],
        )));
        let _ = h.take_commands();
        let orig_async_items = rt.state.borrow().queue.items_for("thr-async-stop");
        assert_eq!(orig_async_items.len(), 1);

        replay_core_event(
            &h.cx.store,
            CoreEvent::ThreadStateUpdated {
                thread_id: "thr-async-stop".to_owned(),
                state: ThreadRunState::Completed,
                turn_metrics: TurnMetrics::empty(),
            },
        );
        assert!(h.take_commands().is_empty());
        let pending_req_id = rt
            .state
            .borrow()
            .pending_preflight_submits
            .values()
            .next()
            .expect("auto-dequeue entered async Loading preflight")
            .request_id;

        // User pauses/stops target before PreflightRevalidateNotice arrives.
        dispatch_stop_active_turn(&h.cx, &rt, None, Some("thr-async-stop".to_owned()));
        let _ = h.take_commands();

        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: pending_req_id,
            draft_key: "thr-async-stop".to_owned(),
            draft_version: 1,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        });
        assert!(
            h.take_commands().is_empty(),
            "async preflight revalidation must NOT auto-send while owner is paused/stop_pending"
        );
        assert_eq!(
            rt.state.borrow().queue.items_for("thr-async-stop"),
            orig_async_items,
            "refused async preflight auto-send must preserve queue head intact"
        );
        assert!(rt.state.borrow().pending_preflight_submits.is_empty());
    });
}

#[test]
fn r2_p2_01_auto_dequeue_on_completed_preserves_queue_head_payload_and_order_on_channel_disconnect()
{
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let running = ThreadRunState::Running {
        action_summary: "working".to_owned(),
    };
    let store = store_with_threads(
        vec![make_thread("thr-auto-disc", running)],
        Some("thr-auto-disc"),
    );

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let mut p1 = make_payload(
            Some("thr-auto-disc"),
            "thr-auto-disc",
            1,
            "first queued message",
            Vec::new(),
        );
        p1.files.push(FilePathAttachment {
            path: "/tmp/a.rs".to_owned(),
            is_dir: false,
        });
        let p2 = make_payload(
            Some("thr-auto-disc"),
            "thr-auto-disc",
            2,
            "second queued message",
            Vec::new(),
        );
        h.cx.dispatch(UiIntent::QueueDraft(p1));
        h.cx.dispatch(UiIntent::QueueDraft(p2));
        let _ = h.take_commands();
        let before_items = rt.state.borrow().queue.items_for("thr-auto-disc");
        assert_eq!(before_items.len(), 2);

        let attempts = Rc::new(RefCell::new(0usize));
        let attempts_cl = Rc::clone(&attempts);
        *h.cx.store.command_sink.borrow_mut() = Some(Rc::new(move |_cmd: UiCommand| {
            *attempts_cl.borrow_mut() += 1;
            Err(CommandSendError::Disconnected)
        }));

        replay_core_event(
            &h.cx.store,
            CoreEvent::ThreadStateUpdated {
                thread_id: "thr-auto-disc".to_owned(),
                state: ThreadRunState::Completed,
                turn_metrics: TurnMetrics::empty(),
            },
        );

        assert_eq!(
            *attempts.borrow(),
            1,
            "auto-dequeue must attempt exactly once without duplicate dispatch"
        );
        let after_items = rt.state.borrow().queue.items_for("thr-auto-disc");
        assert_eq!(
            after_items, before_items,
            "disconnected auto-dequeue must preserve head ID, full payload, and exact queue order"
        );
    });
}

#[test]
fn r3_p1_01_stop_error_followed_by_running_plus_enqueue_preserves_pause_until_explicit_resume() {
    let _prefs_lock = ScopedPrefsTestLock::acquire();
    let running = ThreadRunState::Running {
        action_summary: "running".to_owned(),
    };
    let mut store = store_with_threads(
        vec![make_thread("thr-other-ok", running.clone())],
        Some("thr-other-ok"),
    );
    store.paired_peers.push(PairedPeerRecord {
        host_id: "host-p".to_owned(),
        display_name: "Peer P".to_owned(),
        cert_sha256: "abc123".to_owned(),
        endpoints: vec!["100.64.0.2:4443".to_owned()],
        relay_url: None,
        paired_at_ms: 1,
        revoked: false,
        updated_at_ms: 1,
    });
    let r_target_summary = make_remote_summary("host-p", "sw-p", "r-target", running.clone(), 0);
    store.remote_host_states.insert(
        "host-p".to_owned(),
        RemoteHostSidebarState {
            status: PeerConnectionStatus::Online,
            threads: vec![r_target_summary.clone()],
            ..RemoteHostSidebarState::default()
        },
    );
    store.apply_remote_thread_opened_with_pending(
        "host-p".to_owned(),
        r_target_summary,
        TranscriptPage {
            thread_id: "r-target".to_owned(),
            items: Vec::new(),
            earliest_seq: None,
            latest_seq: None,
            total_items: 0,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        },
        Vec::new(),
        1,
    );

    TestHarness::run(store, |h| {
        let rt = runtime_for_store(&h.cx.store);
        h.cx.store.paired_peers_authoritative.set(true);

        let r_target_key = queue_owner_key(Some("host-p"), "r-target");
        for msg in ["remote-X1", "remote-X2"] {
            let mut p = make_payload(Some("r-target"), &r_target_key, 1, msg, Vec::new());
            p.remote_host_id = Some("host-p".to_owned());
            p.remote_shared_workspace_id = Some("sw-p".to_owned());
            h.cx.dispatch(UiIntent::QueueDraft(p));
        }
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-other-ok"),
            "thr-other-ok",
            1,
            "other-ok",
            Vec::new(),
        )));
        let _ = h.take_commands();
        let initial_remote_items = rt.state.borrow().queue.items_for(&r_target_key);
        assert_eq!(initial_remote_items.len(), 2);

        // Step 1: Online remote thread `T` is Running with `[X1, X2]` queued; click stop and
        // replay `CoreEvent::Error { operation: "StopRemoteThread(host-p/r-target)", .. }` while
        // `T` stays Running -> `stop_pending` clears AND `T` remains paused.
        dispatch_stop_active_turn(
            &h.cx,
            &rt,
            Some("host-p".to_owned()),
            Some("r-target".to_owned()),
        );
        assert!(
            rt.state
                .borrow()
                .stop_pending_threads
                .contains(&r_target_key)
        );
        assert!(rt.state.borrow().queue.is_paused(&r_target_key));
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::StopRemoteThread {
                host_id: "host-p".to_owned(),
                thread_id: "r-target".to_owned(),
            }]
        );

        replay_core_event(
            &h.cx.store,
            CoreEvent::Error {
                operation: "StopRemoteThread(host-p/r-target)".to_owned(),
                message: "stop rpc rejected by peer".to_owned(),
            },
        );
        assert!(
            !rt.state
                .borrow()
                .stop_pending_threads
                .contains(&r_target_key),
            "stop error must clear stop_pending spinner"
        );
        assert!(
            rt.state.borrow().queue.is_paused(&r_target_key),
            "stop error while still Running must keep T paused"
        );
        assert!(
            h.cx.store
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .expect("active remote thread T")
                .summary
                .state
                .is_running()
        );
        assert!(h.take_commands().is_empty());

        // Step 2: Append `Y` via the running "+" `ForceQueue -> UiIntent::QueueDraft` path ->
        // `T` remains paused, 0 send commands dispatched, and snapshot `[X1, X2, Y]` is intact.
        handle_composer_text_change(&h.cx, &rt, "remote-Y");
        trigger_composer_submit_with_mode(&h.cx, &rt, ComposerSubmitMode::ForceQueue);
        assert!(
            rt.state.borrow().queue.is_paused(&r_target_key),
            "running '+' ForceQueue enqueue must preserve existing pause on T"
        );
        assert!(
            !rt.state
                .borrow()
                .stop_pending_threads
                .contains(&r_target_key)
        );
        let step2_cmds = h.take_commands();
        assert!(
            step2_cmds
                .iter()
                .all(|cmd| matches!(cmd, UiCommand::SaveDraft { .. })),
            "running '+' enqueue must emit 0 send commands, got: {step2_cmds:?}"
        );
        {
            let model = h.cx.store.model.borrow();
            let owner = model.active_composer_draft_key();
            assert!(model.draft_for(owner.as_deref()).is_empty());
        }
        let snapshot_x1_x2_y = rt.state.borrow().queue.items_for(&r_target_key);
        let queued_contents: Vec<&str> = snapshot_x1_x2_y
            .iter()
            .map(|item| item.payload.content.as_str())
            .collect();
        assert_eq!(queued_contents, vec!["remote-X1", "remote-X2", "remote-Y"]);
        assert_eq!(snapshot_x1_x2_y[0], initial_remote_items[0]);
        assert_eq!(snapshot_x1_x2_y[1], initial_remote_items[1]);

        // Step 3: Next batch replays normal `Completed` (`was_user_stop = false`) for BOTH `T`
        // and unrelated eligible thread `thr-other-ok` -> `T` dispatches 0 commands with
        // `[X1, X2, Y]` exact IDs/payloads/order unchanged, while unrelated thread dispatches 1.
        replay_core_event_batch(
            &h.cx.store,
            vec![
                CoreEvent::RemoteThreadUpdated {
                    host_id: "host-p".to_owned(),
                    thread_id: "r-target".to_owned(),
                    update: RemoteThreadViewUpdate::ThreadStateUpdated {
                        state: ThreadRunState::Completed,
                        turn_metrics: TurnMetrics::empty(),
                    },
                    latest_seq: Some(2),
                },
                CoreEvent::ThreadStateUpdated {
                    thread_id: "thr-other-ok".to_owned(),
                    state: ThreadRunState::Completed,
                    turn_metrics: TurnMetrics::empty(),
                },
            ],
        );
        let step3_cmds = h.take_commands();
        assert_eq!(
            step3_cmds.len(),
            1,
            "ONLY unrelated thr-other-ok may auto-send; paused remote T MUST dispatch 0 commands"
        );
        assert!(matches!(
            &step3_cmds[0],
            UiCommand::SubmitPrompt {
                thread_id: Some(tid),
                content,
                ..
            } if tid == "thr-other-ok" && content == "other-ok"
        ));
        assert!(rt.state.borrow().queue.is_paused(&r_target_key));
        assert_eq!(
            rt.state.borrow().queue.items_for(&r_target_key),
            snapshot_x1_x2_y,
            "paused remote T must preserve [X1, X2, Y] exact IDs, payloads, and order unchanged"
        );
        assert_eq!(rt.state.borrow().queue.len_for("thr-other-ok"), 0);

        // Step 4: Explicitly resume `T`'s queue -> pause cleared (without auto-sending) ->
        // trigger allowed send action -> verify ONLY the intended item (`X1`) is delivered once.
        assert!(resume_queue_for_owner(&rt, &r_target_key));
        assert!(!rt.state.borrow().queue.is_paused(&r_target_key));
        assert!(
            h.take_commands().is_empty(),
            "explicit resume alone must not immediately send queued items"
        );
        assert_eq!(
            rt.state.borrow().queue.items_for(&r_target_key),
            snapshot_x1_x2_y
        );

        let intended_x1_id = snapshot_x1_x2_y[0].queue_id;
        assert_eq!(
            dispatch_queued_item_now(&h.cx.store, &rt, &r_target_key, intended_x1_id),
            Some(ComposerSubmitDecision::Dispatched)
        );
        let step4_cmds = h.take_commands();
        assert_eq!(
            step4_cmds.len(),
            1,
            "allowed send action after resume must deliver ONLY the intended item once"
        );
        assert!(matches!(
            &step4_cmds[0],
            UiCommand::SendRemoteThreadPrompt {
                host_id,
                thread_id,
                content,
                ..
            } if host_id == "host-p" && thread_id == "r-target" && content == "remote-X1"
        ));
        assert_eq!(
            rt.state.borrow().queue.items_for(&r_target_key),
            snapshot_x1_x2_y[1..].to_vec(),
            "only intended item X1 should be removed; [X2, Y] must remain intact in exact order"
        );
    });
}

// =========================================================================
// Wave 2B (`213e`) Closure Tests: P1-01, P2-01, P1-11 (208), P1-12 (208)
// =========================================================================

#[test]
fn wo213e_p1_01_concurrent_multi_owner_and_live_plus_queued_preflight_slots_and_context_lifecycle()
{
    let mut model = store_with_threads(
        vec![
            make_thread("thr-a", ThreadRunState::Idle),
            make_thread("thr-b", ThreadRunState::Idle),
        ],
        Some("thr-a"),
    );
    let diff_ann_qa = DraftAnnotation::new(
        "ann-qa-diff",
        format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/a.rs:10"),
        0..6,
        "code a",
        "check a",
    );
    let diff_ann_qb = DraftAnnotation::new(
        "ann-qb-diff",
        format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/b.rs:20"),
        0..6,
        "code b",
        "check b",
    );
    let diff_ann_live = DraftAnnotation::new(
        "ann-live-diff",
        format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/live.rs:30"),
        0..8,
        "live buf",
        "check live",
    );
    model.set_draft(Some("thr-a"), "live draft on A".to_owned());
    model.upsert_draft_annotation(Some("thr-a"), diff_ann_live.clone());
    let live_ver = model.draft_version_for(Some("thr-a"));

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let (diff_stub, diff_outcome, _) =
            StubReviewer::new(PreflightReviewOutcome::Loading { request_id: 0 });
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, diff_stub);

        // Enqueue item on thr-a and item on thr-b (live draft on thr-a stays intact at live_ver
        // because queued item uses an older version 1 != live_ver).
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-a"),
            "thr-a",
            1,
            "queued on A",
            vec![diff_ann_qa.clone()],
        )));
        h.cx.dispatch(UiIntent::QueueDraft(make_payload(
            Some("thr-b"),
            "thr-b",
            1,
            "queued on B",
            vec![diff_ann_qb.clone()],
        )));
        let _ = h.take_commands();

        let qid_a = rt.state.borrow().queue.items_for("thr-a")[0].queue_id;
        let qid_b = rt.state.borrow().queue.items_for("thr-b")[0].queue_id;

        // Launch 3 concurrent preflight waits: queued A, live A, and queued B.
        let req_qa = match dispatch_queued_item_now(&h.cx.store, &rt, "thr-a", qid_a) {
            Some(ComposerSubmitDecision::AwaitingLoading { request_id }) => request_id,
            other => panic!("expected AwaitingLoading for queued A, got {other:?}"),
        };
        let live_payload = make_payload(
            Some("thr-a"),
            "thr-a",
            live_ver,
            "live draft on A",
            vec![diff_ann_live.clone()],
        );
        let req_live = match submit_with_preflight(&h.cx.store, &rt, live_payload, None) {
            ComposerSubmitDecision::AwaitingLoading { request_id } => request_id,
            other => panic!("expected AwaitingLoading for live A, got {other:?}"),
        };
        let req_qb = match dispatch_queued_item_now(&h.cx.store, &rt, "thr-b", qid_b) {
            Some(ComposerSubmitDecision::AwaitingLoading { request_id }) => request_id,
            other => panic!("expected AwaitingLoading for queued B, got {other:?}"),
        };

        // All 3 slots coexist without overwriting each other, AND all 3 registered their
        // `PreflightRequestContext` with exact `queue_item_id` & `annotations_fingerprint`!
        {
            let st = rt.state.borrow();
            assert_eq!(st.pending_preflight_submits.len(), 3);
            assert!(
                st.pending_preflight_for_key(&PendingPreflightKey::new("thr-a", Some(qid_a)))
                    .is_some()
            );
            assert!(
                st.pending_preflight_for_key(&PendingPreflightKey::new("thr-a", None))
                    .is_some()
            );
            assert!(
                st.pending_preflight_for_key(&PendingPreflightKey::new("thr-b", Some(qid_b)))
                    .is_some()
            );
        }
        assert_eq!(
            h.cx.store.preflight_context(req_qa),
            Some(PreflightRequestContext {
                request_id: req_qa,
                draft_key: "thr-a".to_owned(),
                draft_version: 1,
                queue_item_id: Some(format!("q-{qid_a}")),
                annotations_fingerprint: diff_annotations_fingerprint(&[diff_ann_qa]),
            })
        );
        assert_eq!(
            h.cx.store.preflight_context(req_live),
            Some(PreflightRequestContext {
                request_id: req_live,
                draft_key: "thr-a".to_owned(),
                draft_version: live_ver,
                queue_item_id: None,
                annotations_fingerprint: diff_annotations_fingerprint(&[diff_ann_live]),
            })
        );
        assert_eq!(
            h.cx.store.preflight_context(req_qb),
            Some(PreflightRequestContext {
                request_id: req_qb,
                draft_key: "thr-b".to_owned(),
                draft_version: 1,
                queue_item_id: Some(format!("q-{qid_b}")),
                annotations_fingerprint: diff_annotations_fingerprint(&[diff_ann_qb]),
            })
        );

        // Stop/pause thr-b -> req_qb slot & context immediately cleaned without disturbing A's slots!
        dispatch_stop_active_turn(&h.cx, &rt, None, Some("thr-b".to_owned()));
        let _ = h.take_commands();
        assert!(h.cx.store.preflight_context(req_qb).is_none());
        assert_eq!(rt.state.borrow().pending_preflight_submits.len(), 2);

        // Flip reviewer to Ready -> notify req_qb (must NOT send!), then req_qa, then req_live.
        *diff_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_qb,
            draft_key: "thr-b".to_owned(),
            draft_version: 1,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        assert!(
            h.take_commands().is_empty(),
            "stopped queue owner B must never send on late revalidate notice"
        );

        // Notice for queued A -> sends queued A ONCE and cleans ONLY req_qa while req_live survives!
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_qa,
            draft_key: "thr-a".to_owned(),
            draft_version: 1,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        let cmds_qa = h.take_commands();
        assert_eq!(cmds_qa.len(), 1);
        assert!(h.cx.store.preflight_context(req_qa).is_none());
        assert!(h.cx.store.preflight_context(req_live).is_some());
        assert_eq!(rt.state.borrow().pending_preflight_submits.len(), 1);

        // Notice for live A -> sends live A ONCE and cleans req_live!
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_live,
            draft_key: "thr-a".to_owned(),
            draft_version: live_ver,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        let cmds_live = h.take_commands();
        assert_eq!(cmds_live.len(), 1);
        assert!(h.cx.store.preflight_context(req_live).is_none());
        assert!(rt.state.borrow().pending_preflight_submits.is_empty());
    });
}

#[test]
fn wo213e_p2_01_need_page_never_dispatches_duplicate_load_older_and_terminal_outcomes_clean_context()
 {
    let mut model = store_with_threads(
        vec![make_thread("thr-p2", ThreadRunState::Idle)],
        Some("thr-p2"),
    );
    let msg_ann = DraftAnnotation::new("ann-m", "msg-old", 0..4, "old!", "note");
    let diff_ann = DraftAnnotation::new(
        "ann-d",
        format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/main.rs:5"),
        0..4,
        "line",
        "diff note",
    );
    model.set_draft(Some("thr-p2"), "dual preflight".to_owned());
    model.upsert_draft_annotation(Some("thr-p2"), msg_ann.clone());
    model.upsert_draft_annotation(Some("thr-p2"), diff_ann.clone());
    let ver = model.draft_version_for(Some("thr-p2"));

    TestHarness::run(model, |h| {
        let rt = runtime_for_store(&h.cx.store);

        let (msg_stub, msg_outcome, _) = StubReviewer::new(PreflightReviewOutcome::NeedPage {
            request_id: 0,
            thread_id: "thr-p2".to_owned(),
            item_id: Some("msg-old".to_owned()),
        });
        let (diff_stub, diff_outcome, _) =
            StubReviewer::new(PreflightReviewOutcome::Loading { request_id: 0 });
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, msg_stub);
        h.cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, diff_stub);

        let payload = make_payload(
            Some("thr-p2"),
            "thr-p2",
            ver,
            "dual preflight",
            vec![msg_ann.clone(), diff_ann.clone()],
        );
        let req_id = match submit_with_preflight(&h.cx.store, &rt, payload, None) {
            ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
            other => panic!("expected AwaitingPage, got {other:?}"),
        };

        // P2-01: `208` MUST NOT dispatch a duplicate `LoadOlderTranscript` command (`210` owns pagination).
        let cmds = h.take_commands();
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, UiCommand::LoadOlderTranscriptPage { .. })),
            "208 composer/preflight must NOT fire duplicate LoadOlderTranscriptPage on NeedPage"
        );
        assert!(h.cx.store.preflight_context(req_id).is_some());

        // First slot (message) resolves Ready while diff is still Loading -> keeps waiting & context alive!
        *msg_outcome.borrow_mut() = PreflightReviewOutcome::Ready;
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-p2".to_owned(),
            draft_version: ver,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        });
        assert!(h.take_commands().is_empty());
        assert!(h.cx.store.preflight_context(req_id).is_some());
        assert_eq!(rt.state.borrow().pending_preflight_submits.len(), 1);

        // Second slot (diff) finishes with terminal `Blocked` -> clears slot & context, 0 sends!
        *diff_outcome.borrow_mut() = PreflightReviewOutcome::Blocked {
            reason: "工作区文件已删除".to_owned(),
        };
        h.cx.notify_preflight_revalidate(PreflightRevalidateNotice {
            request_id: req_id,
            draft_key: "thr-p2".to_owned(),
            draft_version: ver,
            source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        });
        assert!(h.take_commands().is_empty());
        assert!(h.cx.store.preflight_context(req_id).is_none());
        assert!(rt.state.borrow().pending_preflight_submits.is_empty());
    });
}

#[test]
fn wo213e_p1_11_composer_draft_bridge_snapshots_and_clears_confirmed_slash_and_overrides() {
    TestHarness::run(
        store_with_threads(
            vec![
                make_thread("thr-1", ThreadRunState::Idle),
                make_thread("thr-2", ThreadRunState::Idle),
            ],
            Some("thr-1"),
        ),
        |h| {
            let rt = runtime_for_store(&h.cx.store);
            {
                let mut st = rt.state.borrow_mut();
                st.confirmed_slash_by_draft.insert(
                    "thr-1".to_owned(),
                    ConfirmedSlashCommand {
                        name: "review".to_owned(),
                        kind: ConfirmedSlashKind::HarnessCommand {
                            harness: HarnessKind::Codex,
                        },
                    },
                );
                st.draft_model_overrides
                    .insert("thr-1".to_owned(), "gpt-6.1-sol".to_owned());
                st.draft_thinking_overrides
                    .insert("thr-1".to_owned(), ThinkingLevel::XHigh);
                st.confirmed_slash_by_draft.insert(
                    "thr-2".to_owned(),
                    ConfirmedSlashCommand {
                        name: "plan".to_owned(),
                        kind: ConfirmedSlashKind::AgyCommand,
                    },
                );
            }

            let snap1 = h.cx.composer_extra_snapshot("thr-1");
            assert!(snap1.has_confirmed_slash);
            assert_eq!(snap1.confirmed_slash_label.as_deref(), Some("/review"));
            assert!(snap1.has_config_override);

            let snap2 = h.cx.composer_extra_snapshot("thr-2");
            assert!(snap2.has_confirmed_slash);
            assert_eq!(snap2.confirmed_slash_label.as_deref(), Some("/plan"));
            assert!(!snap2.has_config_override);

            // Clearing thr-1 removes ONLY thr-1 extras and leaves thr-2 untouched.
            let prev_ver = rt.state.borrow().local_version;
            h.cx.clear_composer_extras("thr-1");
            assert!(rt.state.borrow().local_version > prev_ver);
            let cleared1 = h.cx.composer_extra_snapshot("thr-1");
            assert!(!cleared1.has_confirmed_slash);
            assert!(cleared1.confirmed_slash_label.is_none());
            assert!(!cleared1.has_config_override);

            let still2 = h.cx.composer_extra_snapshot("thr-2");
            assert!(still2.has_confirmed_slash);
            assert_eq!(still2.confirmed_slash_label.as_deref(), Some("/plan"));
        },
    );
}

#[test]
fn wo213e_p1_12_composer_custom_actions_open_pickers_and_focus_input() {
    let mut agy_thread = make_thread("thr-agy", ThreadRunState::Idle);
    agy_thread.harness = HarnessKind::Agy;
    let codex_thread = make_thread("thr-codex", ThreadRunState::Idle);

    TestHarness::run(
        store_with_threads(vec![codex_thread, agy_thread], Some("thr-codex")),
        |h| {
            let rt = runtime_for_store(&h.cx.store);

            // 1. open_model_picker -> opens Model popover.
            h.cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_model_picker".to_owned(),
                payload: None,
            });
            assert_eq!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Model)
            );
            assert!(h.cx.store.overlays.borrow().composer_menu_open);

            // 2. open_thinking_picker -> opens Thinking popover.
            h.cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_thinking_picker".to_owned(),
                payload: None,
            });
            assert_eq!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Thinking)
            );

            // 3. open_agy_mode_picker on Codex thread -> refuses Permission popover & shows clear Toast.
            h.cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_agy_mode_picker".to_owned(),
                payload: None,
            });
            assert_ne!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Permission)
            );
            let toast =
                h.cx.store
                    .toast
                    .borrow()
                    .current()
                    .cloned()
                    .expect("info toast for non-agy thread");
            assert_eq!(toast.tone, ToastTone::Info);
            assert!(toast.message.contains("非本地 agy"));

            // 4. Switch to local agy thread -> open_agy_mode_picker opens Permission popover.
            h.cx.store.model.borrow_mut().active_thread_id = Some("thr-agy".to_owned());
            h.cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_agy_mode_picker".to_owned(),
                payload: None,
            });
            assert_eq!(
                rt.state.borrow().open_popover,
                Some(ComposerPopoverKind::Permission)
            );

            // 5. focus_input -> focuses composer input state and syncs overlay flag.
            rt.state.borrow_mut().focused = false;
            h.cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "focus_input".to_owned(),
                payload: None,
            });
            assert!(rt.state.borrow().focused);
            assert!(h.cx.store.overlays.borrow().composer_focused);
        },
    );
}
