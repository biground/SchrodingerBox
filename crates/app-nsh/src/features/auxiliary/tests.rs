//! Comprehensive unit tests for WO-212 (`features/auxiliary/**`):
//! 1. BTW reply verification by `(request_id, host_id, thread_id)`: drops stale/late/cancelled
//!    and wrong-session replies, and isolates cross-session replies without contaminating the
//!    currently viewed panel.
//! 2. Origin-preserving citation back into the main composer via explicit `DraftTarget`
//!    (`UiIntent::MutateDraft`): switching away to another thread (local, remote, or blank new
//!    thread `Some("")`) NEVER writes to the newly selected unrelated session.
//! 3. `install(cx)` wiring of `aux-212` `event_observer` & `intent_handler`
//!    (`TriggerSelectionAction(SendToBtw)`, `DismissOverlay(ScratchpadConflict)`, custom intents).
//! 4. Scratchpad independent persistence, create/switch/rename/delete/edit, debounce coalescing,
//!    external disk modification conflict detection with explicit `KeepLocal` / `ReloadFromDisk`
//!    resolutions, and explicit-target `MutateDraft` send + 3-way composer conflict dialog.
//! 5. Static source audit proving zero `< 15px` UI font sizes and zero raw transcript token
//!    subscriptions across all production files in `features/auxiliary/**`.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    ActiveRemoteThreadState, DraftAnnotation, FilePathAttachment, HarnessKind, ImageAttachment,
    SequencedTranscriptItem, ThreadReference, ThreadRunState, ThreadSummary, TranscriptItem,
    TranscriptPage, TurnMetrics, WorkbenchStore,
};
use workbench_core::peer::RemoteThreadSummary;
use workbench_core::store::{GlobalScratchpadDraft, WorkbenchDb};
use workbench_core::theme::ThemeMode;

use crate::bridge::{apply_ui_effect_immediate, handle_intent, reduce};
use crate::contracts::{
    DraftMutation, DraftTarget, FeatureCtx, OverlayDismissTarget, RightPanelRoute, SessionSubTab,
    UiIntent, UnfocusedSelectionAction, WindowScope,
};
use crate::features::build_feature_ports;
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{ToastTone, UiPreferences};

use super::btw::{
    BTW_CONCLUSION_TARGET_ID, BtwManager, BtwOwnerScope, BtwPanelMode, BtwReplyDisposition,
    BtwSelectionInput,
};
use super::scratchpad::{
    ComposerContentSnapshot, ScratchpadConflictResolution, ScratchpadDiskSnapshot,
    ScratchpadExternalConflictAction, ScratchpadFlushOutcome, ScratchpadManager, ScratchpadNote,
    ScratchpadPersistence, ScratchpadSendDecision, evaluate_send_draft_to_composer,
    format_scratchpad_badge_label,
};
use super::{AUX_DOMAIN_ID, install_with_persistence};

static TEST_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn with_reactive_runtime<R>(f: impl FnOnce() -> R) -> R {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, result) = create_root(f);
    owner.dispose();
    result
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let seq = TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wb-wo212-{tag}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn make_thread(id: &str, title: &str, assistant_msg: &str) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: "ws-1".to_owned(),
        title: title.to_owned(),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: Some("gpt-5".to_owned()),
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        archived_history_pages: Vec::new(),
        transcript: vec![
            TranscriptItem::user("u-1", "请解释这段设计", "12:00"),
            TranscriptItem::assistant("a-1", assistant_msg, "12:01", false),
        ],
        total_transcript_items: 2,
        earliest_loaded_seq: Some(1),
        latest_loaded_seq: Some(2),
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

fn make_remote_active(host_id: &str, thread_id: &str, title: &str) -> ActiveRemoteThreadState {
    let base = make_thread(thread_id, title, "远端助手回复内容");
    let summary = RemoteThreadSummary::from_local_summary(host_id, "sw-1", &base);
    let snapshot = TranscriptPage {
        thread_id: thread_id.to_owned(),
        items: vec![
            SequencedTranscriptItem {
                item_seq: 1,
                item: TranscriptItem::user("u-1", "远端提问", "12:00"),
            },
            SequencedTranscriptItem {
                item_seq: 2,
                item: TranscriptItem::assistant("a-1", "远端助手回复内容", "12:01", false),
            },
        ],
        earliest_seq: Some(1),
        latest_seq: Some(2),
        total_items: 2,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    ActiveRemoteThreadState::from_opened(
        host_id.to_owned(),
        format!("Host {host_id}"),
        summary,
        snapshot,
        1,
    )
}

fn make_store_with_threads(threads: Vec<ThreadSummary>, active: Option<&str>) -> WorkbenchStore {
    let mut model = WorkbenchStore::empty_state();
    model.threads = threads;
    model.active_thread_id = active.map(str::to_owned);
    model
}

fn make_feature_ctx(model: WorkbenchStore) -> (Rc<UiStore>, FeatureCtx) {
    let ui = Rc::new(UiStore::new(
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
    let emit: Rc<dyn Fn(UiIntent)> = {
        let ui_emit = Rc::clone(&ui);
        Rc::new(move |intent: UiIntent| handle_intent(&ui_emit, intent))
    };
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&ui.event_observers),
        Rc::clone(&ui.intent_handlers),
        Rc::clone(&*ui.preflight_review.borrow()),
        Rc::clone(&ui.settings_close_interceptors),
        Rc::clone(&ui.focus_consumers),
    ));
    let cx = FeatureCtx {
        store: Rc::clone(&ui),
        emit,
        ports,
        window_scope: WindowScope::Workbench,
    };
    (ui, cx)
}

fn dispatch_core_event_through_reducer(ui: &UiStore, event: CoreEvent) {
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce(ui, event, &mut dirty, &mut effects);
    ui.commit_dirty(&dirty);
    for effect in effects {
        apply_ui_effect_immediate(ui, effect);
    }
}

fn sample_image(id: &str, name: &str) -> ImageAttachment {
    ImageAttachment {
        id: id.to_owned(),
        rel_path: format!("attachments/{id}.png"),
        mime_type: "image/png".to_owned(),
        byte_len: 512,
        width: 120,
        height: 80,
        sha256: format!("sha-{id}"),
        file_name: Some(name.to_owned()),
    }
}

fn sample_file(path: &str) -> FilePathAttachment {
    FilePathAttachment {
        path: path.to_owned(),
        is_dir: false,
    }
}

#[test]
fn btw_verifies_request_id_and_session_identity_and_drops_late_or_wrong_replies() {
    let model = make_store_with_threads(
        vec![
            make_thread("thr-a", "会话 A", "会话 A 的回答"),
            make_thread("thr-b", "会话 B", "会话 B 的回答"),
        ],
        Some("thr-a"),
    );

    let mut mgr = BtwManager::new();
    let scope_a = BtwOwnerScope::local_thread("thr-a", "会话 A");
    let scope_b = BtwOwnerScope::local_thread("thr-b", "会话 B");
    let scope_remote_a = BtwOwnerScope::remote_thread("host-1", "thr-a", "远端 A");

    // Enqueue excerpt on A (zero network request) and start explain -> req_a1.
    let (total, dup) = mgr.enqueue_selection(
        &scope_a,
        &model,
        BtwSelectionInput {
            target_item_id: "a-1".into(),
            source_start: 0,
            source_end: 12,
            quote: "关键结论".into(),
            source_label: None,
            extra_ranges: Vec::new(),
        },
    );
    assert_eq!((total, dup), (1, false));
    assert_eq!(
        mgr.session_for(&scope_a.storage_key()).unwrap().mode,
        BtwPanelMode::Queue
    );

    let plan_a1 = mgr.start_explain(&scope_a, &model).expect("start A1");
    let req_a1 = match plan_a1.ask_command.expect("ask command") {
        UiCommand::AskBtwSideExplain {
            request_id,
            thread_id,
            ..
        } => {
            assert_eq!(thread_id, "thr-a");
            request_id
        }
        other => panic!("unexpected command: {other:?}"),
    };

    // Start a separate explain on remote host with the EXACT same thread_id "thr-a" -> req_r1.
    let mut remote_model = model.clone();
    remote_model.active_remote_thread = Some(make_remote_active("host-1", "thr-a", "远端 A"));
    mgr.ensure_session(&scope_remote_a).queue_question_text = "解释远端片段".into();
    let plan_r1 = mgr
        .start_explain(&scope_remote_a, &remote_model)
        .expect("start remote R1");
    let req_r1 = match plan_r1.ask_command.expect("ask remote") {
        UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
        other => panic!("unexpected command: {other:?}"),
    };
    assert_ne!(req_a1, req_r1);

    // 1. Wrong thread_id for valid request_id -> dropped!
    assert_eq!(
        mgr.handle_delta_with_host(&req_a1, None, "thr-b", "越界污染"),
        BtwReplyDisposition::DroppedStaleOrWrongSession
    );
    // 2. Wrong host_id (remote host masquerading as local request_id) -> dropped!
    assert_eq!(
        mgr.handle_delta_with_host(&req_a1, Some("host-1"), "thr-a", "错主机污染"),
        BtwReplyDisposition::DroppedStaleOrWrongSession
    );
    // 3. Unknown request_id -> dropped!
    assert_eq!(
        mgr.handle_delta_with_host("btw-req-9999", None, "thr-a", "幽灵回包"),
        BtwReplyDisposition::DroppedStaleOrWrongSession
    );

    // 4. Valid delta for A arrives while user views B -> updates ONLY A, NEVER contaminates B or remote A!
    assert_eq!(
        mgr.handle_delta_with_host(&req_a1, None, "thr-a", "本地 A 正确流式输出"),
        BtwReplyDisposition::Applied {
            owner_key: scope_a.storage_key(),
        }
    );
    assert!(mgr.session_for(&scope_b.storage_key()).is_none());
    assert_eq!(
        mgr.session_for(&scope_remote_a.storage_key())
            .unwrap()
            .latest_assistant_conclusion(),
        None
    );
    assert_eq!(
        mgr.session_for(&scope_a.storage_key())
            .unwrap()
            .latest_assistant_conclusion()
            .as_deref(),
        Some("本地 A 正确流式输出")
    );

    // 5. Superseding A with a new request invalidates req_a1 so late req_a1 replies are dropped!
    mgr.ensure_session(&scope_a).queue_question_text = "第二次提问".into();
    let plan_a2 = mgr.start_explain(&scope_a, &model).expect("start A2");
    assert_eq!(plan_a2.cancel_request_id.as_deref(), Some(req_a1.as_str()));
    let req_a2 = match plan_a2.ask_command.expect("ask A2") {
        UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
        other => panic!("unexpected command: {other:?}"),
    };

    assert_eq!(
        mgr.handle_delta_with_host(&req_a1, None, "thr-a", "迟到旧回包"),
        BtwReplyDisposition::DroppedStaleOrWrongSession
    );
    assert_eq!(
        mgr.handle_finished_with_host(&req_a1, None, "thr-a", true, None),
        BtwReplyDisposition::DroppedStaleOrWrongSession
    );
    assert_eq!(
        mgr.session_for(&scope_a.storage_key())
            .unwrap()
            .in_flight_request_id(),
        Some(req_a2.as_str())
    );

    // Valid reply for req_a2 finishes cleanly.
    assert_eq!(
        mgr.handle_delta_with_host(&req_a2, None, "thr-a", "第二次解释结论"),
        BtwReplyDisposition::Applied {
            owner_key: scope_a.storage_key(),
        }
    );
    assert_eq!(
        mgr.handle_finished_with_host(&req_a2, None, "thr-a", true, None),
        BtwReplyDisposition::Applied {
            owner_key: scope_a.storage_key(),
        }
    );
    assert!(
        !mgr.session_for(&scope_a.storage_key())
            .unwrap()
            .is_streaming()
    );
}

#[test]
fn btw_cite_and_insert_after_switching_threads_writes_strictly_to_origin_target() {
    with_reactive_runtime(|| {
        let model = make_store_with_threads(
            vec![
                make_thread("thr-origin", "原发起会话 A", "原会话上下文"),
                make_thread("thr-other", "无关新会话 B", "新会话上下文"),
            ],
            Some("thr-origin"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        // Pre-seed thread B's draft so we can prove switching to B never mutates B's draft.
        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-other".to_owned()),
                expected_version: None,
                mutation: DraftMutation::SetText("会话 B 原有草稿".to_owned()),
            },
        );

        // Start `/btw` on `thr-origin`.
        let scope_origin = BtwOwnerScope::from_store(&ui.model.borrow());
        assert_eq!(scope_origin.thread_id, "thr-origin");
        let req_id = {
            let mut guard = ctrl.borrow_mut();
            guard.btw.ensure_session(&scope_origin).queue_question_text =
                "解释 A 的核心逻辑".into();
            let model = ui.model.borrow();
            let plan = guard
                .btw
                .start_explain(&scope_origin, &model)
                .expect("start");
            match plan.ask_command.expect("ask") {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected command: {other:?}"),
            }
        };

        // Deliver streaming delta + finished via real `reducer::reduce` -> `event_observer("aux-212")`.
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req_id.clone(),
                thread_id: "thr-origin".to_owned(),
                delta: "结论：采用单写者状态机隔离并发修改。".to_owned(),
            },
        );
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainFinished {
                request_id: req_id,
                thread_id: "thr-origin".to_owned(),
                ok: true,
                error: None,
            },
        );

        // User switches away to unrelated session B (`thr-other`)!
        ui.model.borrow_mut().active_thread_id = Some("thr-other".to_owned());

        // Trigger cite back into main composer (both quote annotation & text insert) via Custom intent
        // referencing origin's storage key while active thread is B.
        let origin_key = scope_origin.storage_key();
        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "cite_btw_conclusion".to_owned(),
                payload: Some(origin_key.clone()),
            },
        );
        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "insert_btw_conclusion_text".to_owned(),
                payload: Some(origin_key),
            },
        );

        // Verify ONLY `thr-origin` received the quote annotation and conclusion text; `thr-other` is untouched!
        let model = ui.model.borrow();
        let origin_anns = model.draft_annotations_for(Some("thr-origin"));
        assert_eq!(origin_anns.len(), 1);
        assert_eq!(origin_anns[0].target_item_id, BTW_CONCLUSION_TARGET_ID);
        assert!(origin_anns[0].quote.contains("单写者状态机"));
        assert!(
            model
                .draft_payload_for(Some("thr-origin"))
                .text
                .contains("单写者状态机")
        );

        assert!(
            model.draft_annotations_for(Some("thr-other")).is_empty(),
            "switching away MUST NOT leak btw citation into newly selected thread B"
        );
        assert_eq!(
            model.draft_payload_for(Some("thr-other")).text,
            "会话 B 原有草稿",
            "switching away MUST NOT overwrite newly selected thread B's draft text"
        );
    });
}

#[test]
fn btw_origin_local_new_thread_uses_explicit_empty_target_and_never_writes_active_thread() {
    with_reactive_runtime(|| {
        // Start in blank local new-thread state (`active_thread_id == None`).
        let model = make_store_with_threads(
            vec![make_thread("thr-existing", "已有会话", "已有内容")],
            None,
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        let scope_blank = BtwOwnerScope::from_store(&ui.model.borrow());
        assert_eq!(scope_blank.draft_target, DraftTarget::LocalNewThread);
        let req_id = {
            let mut guard = ctrl.borrow_mut();
            guard.btw.ensure_session(&scope_blank).queue_question_text = "空态提问".into();
            let model = ui.model.borrow();
            let plan = guard
                .btw
                .start_explain(&scope_blank, &model)
                .expect("start");
            match plan.ask_command.expect("ask") {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected command: {other:?}"),
            }
        };

        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req_id.clone(),
                thread_id: scope_blank.thread_id.clone(),
                delta: "新会话旁白结论".to_owned(),
            },
        );
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainFinished {
                request_id: req_id,
                thread_id: scope_blank.thread_id.clone(),
                ok: true,
                error: None,
            },
        );

        // Switch to existing thread before citing back!
        ui.model.borrow_mut().active_thread_id = Some("thr-existing".to_owned());

        let cite_intent = ctrl
            .borrow_mut()
            .btw
            .build_cite_conclusion_intent(&scope_blank.storage_key())
            .expect("cite intent");
        match &cite_intent {
            UiIntent::MutateDraft { target_owner, .. } => {
                assert_eq!(
                    target_owner.as_deref(),
                    Some(""),
                    "LocalNewThread MUST serialize to Some(\"\"), never None (Current)"
                );
            }
            other => panic!("expected MutateDraft, got {other:?}"),
        }

        handle_intent(&ui, cite_intent);

        let model = ui.model.borrow();
        assert_eq!(model.draft_annotations_for(None).len(), 1);
        assert!(
            model.draft_annotations_for(Some("thr-existing")).is_empty(),
            "LocalNewThread citation MUST NOT pollute newly switched active thread"
        );
    });
}

#[test]
fn btw_remote_origin_citation_never_writes_local_thread_with_same_thread_id() {
    with_reactive_runtime(|| {
        let mut model = make_store_with_threads(
            vec![make_thread("shared-tid", "本地同名会话", "本地内容")],
            Some("shared-tid"),
        );
        model.active_remote_thread = Some(make_remote_active(
            "host-alpha",
            "shared-tid",
            "远端同名会话",
        ));
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        let remote_scope = BtwOwnerScope::from_store(&ui.model.borrow());
        assert_eq!(remote_scope.host_id.as_deref(), Some("host-alpha"));
        assert_eq!(remote_scope.thread_id, "shared-tid");
        let expected_remote_draft_key =
            WorkbenchStore::remote_draft_key("host-alpha", "shared-tid");
        assert_eq!(
            remote_scope.draft_target,
            DraftTarget::Thread(expected_remote_draft_key.clone())
        );

        let req_id = {
            let mut guard = ctrl.borrow_mut();
            guard.btw.ensure_session(&remote_scope).queue_question_text = "解释远端逻辑".into();
            let model = ui.model.borrow();
            let plan = guard
                .btw
                .start_explain(&remote_scope, &model)
                .expect("start");
            match plan.ask_command.expect("ask") {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected command: {other:?}"),
            }
        };

        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req_id.clone(),
                thread_id: "shared-tid".to_owned(),
                delta: "远端隔离结论".to_owned(),
            },
        );
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainFinished {
                request_id: req_id,
                thread_id: "shared-tid".to_owned(),
                ok: true,
                error: None,
            },
        );

        // Close remote view and switch back to the LOCAL thread with the exact same `thread_id`.
        ui.model.borrow_mut().active_remote_thread = None;
        ui.model.borrow_mut().active_thread_id = Some("shared-tid".to_owned());

        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "cite_btw_conclusion".to_owned(),
                payload: Some(remote_scope.storage_key()),
            },
        );

        let model = ui.model.borrow();
        assert_eq!(
            model
                .draft_annotations_for(Some(&expected_remote_draft_key))
                .len(),
            1
        );
        assert!(
            model.draft_annotations_for(Some("shared-tid")).is_empty(),
            "remote /btw citation must NEVER leak into local thread sharing the same thread_id"
        );
    });
}

#[test]
fn install_handles_send_to_btw_selection_action_and_opens_btw_route() {
    with_reactive_runtime(|| {
        let model = make_store_with_threads(
            vec![make_thread(
                "thr-sel",
                "选区会话",
                "这是一段可发送给旁白解释的文本",
            )],
            Some("thr-sel"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        ui.overlays.borrow_mut().has_clearable_selection = true;
        ctrl.borrow_mut().btw.pending_selection = Some(BtwSelectionInput {
            target_item_id: "a-1".into(),
            source_start: 0,
            source_end: 18,
            quote: "划词选中的内容".into(),
            source_label: None,
            extra_ranges: Vec::new(),
        });

        handle_intent(
            &ui,
            UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::SendToBtw),
        );

        assert_eq!(
            ui.signals.right_panel_route.get_untracked(),
            RightPanelRoute::Session(SessionSubTab::Btw)
        );
        assert!(ui.signals.right_panel_open.get_untracked());
        assert!(!ui.overlays.borrow().has_clearable_selection);

        let scope = BtwOwnerScope::from_store(&ui.model.borrow());
        let guard = ctrl.borrow();
        let queue = guard.btw.queue_for(&scope.storage_key());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].quote, "划词选中的内容");
        assert!(
            !guard
                .btw
                .session_for(&scope.storage_key())
                .unwrap()
                .is_streaming(),
            "collecting selection into /btw queue must trigger zero network requests"
        );
    });
}

#[test]
fn scratchpad_crud_debounced_save_and_independent_persistence_roundtrip() {
    let dir = temp_test_dir("scratchpad-crud");
    let store_path = dir.join("scratchpad_notes.json");

    {
        let mut mgr =
            ScratchpadManager::new(ScratchpadPersistence::with_file_path(store_path.clone()));
        assert_eq!(mgr.notes.len(), 1);
        let first_id = mgr.active_note_id.clone().expect("default note");

        // Create second note, switch, rename, edit repeatedly within debounce window.
        let second_id = mgr.create_note(Some("发布检查清单".into()), Some("会话 A".into()), 1_000);
        assert_eq!(mgr.active_note_id.as_deref(), Some(second_id.as_str()));
        assert!(mgr.select_note(&first_id));
        assert!(mgr.rename_note(&first_id, "架构速记", 1_050));
        assert!(mgr.select_note(&second_id));

        let rev1 = mgr
            .edit_active_content("第 1 版".into(), 1_100)
            .expect("edit 1");
        let rev2 = mgr
            .edit_active_content("第 2 版（合并防抖）".into(), 1_200)
            .expect("edit 2");
        assert!(rev2 > rev1);

        // Before debounce deadline (1_200 + 450 = 1_650), flush_if_due must NOT write yet.
        assert_eq!(mgr.flush_if_due(1_500), ScratchpadFlushOutcome::NotDue);
        assert_eq!(mgr.disk_write_count, 0);
        assert!(mgr.dirty);

        // At deadline (1_650), coalesced edits flush in a single atomic disk write.
        assert_eq!(
            mgr.flush_if_due(1_650),
            ScratchpadFlushOutcome::Saved {
                revision: rev2,
                write_count: 1,
            }
        );
        assert!(!mgr.dirty);
        assert!(store_path.is_file());

        // Delete first note and flush.
        assert!(mgr.delete_note(&first_id, 2_000));
        assert_eq!(mgr.notes.len(), 1);
        assert!(matches!(
            mgr.flush_now(2_500),
            ScratchpadFlushOutcome::Saved { write_count: 2, .. }
        ));
    }

    // Reopen fresh manager from disk -> full state preserved across restart.
    let reopened = ScratchpadManager::new(ScratchpadPersistence::with_file_path(store_path));
    assert_eq!(reopened.notes.len(), 1);
    assert_eq!(reopened.notes[0].title, "发布检查清单");
    assert_eq!(reopened.notes[0].content, "第 2 版（合并防抖）");
    assert!(!reopened.dirty);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scratchpad_external_disk_conflict_detects_and_resolves_both_keep_local_and_reload() {
    let dir = temp_test_dir("scratchpad-conflict");
    let store_path = dir.join("scratchpad_notes.json");

    // Seed initial persisted note.
    let mut mgr = ScratchpadManager::new(ScratchpadPersistence::with_file_path(store_path.clone()));
    let note_id = mgr.active_note_id.clone().expect("active id");
    let _ = mgr.rename_note(&note_id, "同步笔记", 1_000);
    let _ = mgr.edit_active_content("初始内容".into(), 1_000);
    assert!(matches!(
        mgr.flush_now(1_500),
        ScratchpadFlushOutcome::Saved { .. }
    ));

    // --- Path A: External edit while local has dirty unsaved edits -> KeepLocal ---
    let _ = mgr.edit_active_content("本地未保存新内容".into(), 2_000);
    assert!(mgr.dirty);

    // Simulate an external editor modifying the disk file directly.
    let external_snapshot_a = ScratchpadDiskSnapshot {
        active_note_id: Some(note_id.clone()),
        notes: vec![ScratchpadNote {
            id: note_id.clone(),
            title: "外部改动标题 A".into(),
            content: "外部进程写入内容 A".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: 1_000,
            updated_at_ms: 2_100,
        }],
    };
    std::fs::write(
        &store_path,
        external_snapshot_a.to_json_bytes().expect("serialize"),
    )
    .expect("external write A");

    // Flushing MUST NOT silently overwrite disk; it must raise ExternalConflictDetected!
    assert_eq!(
        mgr.flush_now(2_500),
        ScratchpadFlushOutcome::ExternalConflictDetected
    );
    assert!(mgr.external_conflict.is_some());
    assert!(mgr.dirty);

    // Disk still holds external content until user explicitly resolves.
    let on_disk_before = mgr
        .persistence
        .read_disk()
        .expect("read")
        .expect("disk exists");
    assert_eq!(
        on_disk_before.snapshot.notes[0].content,
        "外部进程写入内容 A"
    );

    // User chooses "保留本地" (KeepLocal).
    let keep_outcome = mgr
        .resolve_external_conflict(ScratchpadExternalConflictAction::KeepLocal)
        .expect("keep local");
    assert!(matches!(keep_outcome, ScratchpadFlushOutcome::Saved { .. }));
    assert!(mgr.external_conflict.is_none());
    assert!(!mgr.dirty);
    let on_disk_after_keep = mgr
        .persistence
        .read_disk()
        .expect("read")
        .expect("disk exists");
    assert_eq!(
        on_disk_after_keep.snapshot.notes[0].content,
        "本地未保存新内容"
    );

    // --- Path B: External edit while local has dirty unsaved edits -> ReloadFromDisk ---
    let _ = mgr.edit_active_content("又一次本地未落盘编辑".into(), 3_000);
    let external_snapshot_b = ScratchpadDiskSnapshot {
        active_note_id: Some(note_id.clone()),
        notes: vec![ScratchpadNote {
            id: note_id.clone(),
            title: "外部权威版本 B".into(),
            content: "以磁盘外部版本为准".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: 1_000,
            updated_at_ms: 3_100,
        }],
    };
    std::fs::write(
        &store_path,
        external_snapshot_b.to_json_bytes().expect("serialize"),
    )
    .expect("external write B");

    assert_eq!(
        mgr.flush_now(3_500),
        ScratchpadFlushOutcome::ExternalConflictDetected
    );
    assert!(mgr.external_conflict.is_some());

    // User chooses "重新加载磁盘" (ReloadFromDisk).
    let reload_outcome = mgr
        .resolve_external_conflict(ScratchpadExternalConflictAction::ReloadFromDisk)
        .expect("reload");
    assert_eq!(reload_outcome, ScratchpadFlushOutcome::NotDue);
    assert!(mgr.external_conflict.is_none());
    assert!(!mgr.dirty);
    assert_eq!(mgr.active_note().unwrap().title, "外部权威版本 B");
    assert_eq!(mgr.active_note().unwrap().content, "以磁盘外部版本为准");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scratchpad_send_and_quote_use_explicit_draft_target_and_handle_three_way_conflict() {
    with_reactive_runtime(|| {
        let model = make_store_with_threads(
            vec![make_thread("thr-sp", "草稿纸测试会话", "正文")],
            Some("thr-sp"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        let note_id = {
            let mut guard = ctrl.borrow_mut();
            let id = guard.scratchpad.create_note(
                Some("待发送指令".into()),
                Some("草稿纸测试会话".into()),
                1_000,
            );
            let _ = guard
                .scratchpad
                .edit_active_content("草稿纸指令正文".into(), 1_001);
            let _ = guard
                .scratchpad
                .attach_image_to_active(sample_image("img-1", "shot.png"), 1_002);
            let _ = guard
                .scratchpad
                .attach_file_to_active(sample_file("crates/app-nsh/src/lib.rs"), 1_003);
            id
        };

        // 1. Quote into explicit target `thr-sp` via `UiIntent::MutateDraft`.
        let target = DraftTarget::Thread("thr-sp".to_owned());
        let quote_intent = ctrl
            .borrow_mut()
            .scratchpad
            .build_quote_note_intent(&note_id, target.clone())
            .expect("quote intent");
        handle_intent(&ui, quote_intent);
        assert_eq!(
            ui.model
                .borrow()
                .draft_annotations_for(Some("thr-sp"))
                .len(),
            1
        );

        // 2. Non-empty composer triggers 3-way conflict confirmation instead of silently clobbering.
        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-sp".to_owned()),
                expected_version: None,
                mutation: DraftMutation::SetText("当前主输入框未发内容".to_owned()),
            },
        );
        let snap = ComposerContentSnapshot::capture_from_store(&ui);
        assert!(!snap.is_empty());

        let direct_attempt = ctrl.borrow_mut().scratchpad.request_send_note_to_composer(
            &note_id,
            &snap,
            target.clone(),
            2_000,
        );
        assert!(direct_attempt.is_none());
        assert!(ctrl.borrow().scratchpad.send_conflict.is_some());

        // Esc dismiss closes send conflict without modifying composer or removing note.
        handle_intent(
            &ui,
            UiIntent::DismissOverlay(OverlayDismissTarget::ScratchpadConflict),
        );
        assert!(ctrl.borrow().scratchpad.send_conflict.is_none());
        assert_eq!(
            ui.model.borrow().draft_payload_for(Some("thr-sp")).text,
            "当前主输入框未发内容"
        );

        // Re-trigger conflict and resolve with `SaveCurrentAndReplace`.
        let _ = ctrl
            .borrow_mut()
            .scratchpad
            .request_send_note_to_composer(&note_id, &snap, target, 2_100);
        let (intents, saved_prev) = ctrl
            .borrow_mut()
            .scratchpad
            .resolve_send_conflict(
                ScratchpadConflictResolution::SaveCurrentAndReplace,
                &snap,
                Some("草稿纸测试会话".into()),
                2_200,
            )
            .expect("resolve save and replace");
        assert!(saved_prev);
        for intent in intents {
            handle_intent(&ui, intent);
        }

        let model = ui.model.borrow();
        assert_eq!(
            model.draft_payload_for(Some("thr-sp")).text,
            "草稿纸指令正文"
        );
        assert_eq!(model.draft_images_for(Some("thr-sp")).len(), 1);
        assert_eq!(model.draft_files_for(Some("thr-sp")).len(), 1);
        assert!(
            ctrl.borrow()
                .scratchpad
                .notes
                .iter()
                .any(|n| n.content == "当前主输入框未发内容"),
            "previous composer text must be preserved as a new scratchpad note"
        );

        // Verify helper parity for badge formatting & empty composer direct apply.
        assert_eq!(format_scratchpad_badge_label(0), None);
        assert_eq!(format_scratchpad_badge_label(5), Some("5".to_owned()));
        assert_eq!(format_scratchpad_badge_label(120), Some("99+".to_owned()));

        let draft = GlobalScratchpadDraft {
            id: "d-direct".into(),
            content: "空输入框直接送入".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        assert!(matches!(
            evaluate_send_draft_to_composer(
                &draft,
                &ComposerContentSnapshot::default(),
                DraftTarget::LocalNewThread,
            ),
            ScratchpadSendDecision::ApplyDirectly { .. }
        ));
    });
}

#[test]
fn scratchpad_migrates_legacy_sqlite_drafts_on_first_load() {
    let dir = temp_test_dir("scratchpad-sqlite-migrate");
    let db_path = dir.join("workbench.db");
    let json_path = dir.join("scratchpad_notes.json");

    {
        let db = WorkbenchDb::open(&db_path).expect("open sqlite");
        db.upsert_global_scratchpad_draft(&GlobalScratchpadDraft {
            id: "legacy-1".into(),
            content: "来自旧版 SQLite 的全局草稿".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: Some("旧会话".into()),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        })
        .expect("seed legacy sqlite draft");
    }

    let persistence = ScratchpadPersistence {
        file_path: Some(json_path.clone()),
        sqlite_db_path: Some(db_path),
        attachments_dir: dir.join("attachments"),
    };
    let mgr = ScratchpadManager::new(persistence);
    assert_eq!(mgr.notes.len(), 1);
    assert_eq!(mgr.notes[0].id, "legacy-1");
    assert_eq!(mgr.notes[0].content, "来自旧版 SQLite 的全局草稿");
    assert!(json_path.is_file(), "migration should persist json store");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auxiliary_domain_has_zero_sub_15px_ui_font_sizes_and_zero_raw_token_subscriptions() {
    let sources = [
        ("mod.rs", include_str!("mod.rs")),
        ("btw.rs", include_str!("btw.rs")),
        ("scratchpad.rs", include_str!("scratchpad.rs")),
    ];

    for (name, src) in sources {
        // 1. Forbid GPUI legacy sub-15px font accessors (`meta()`, `caption()`, `micro_label()`, etc.).
        for forbidden in [
            "fonts.meta()",
            "fonts.caption()",
            "fonts.micro_label()",
            "fonts.engine_badge()",
        ] {
            assert!(
                !src.contains(forbidden),
                "{name} must not use sub-15px font helper `{forbidden}`"
            );
        }

        // 2. Every literal `text_size(px(<num>))` must be >= 15.0.
        let mut cursor = src;
        while let Some(pos) = cursor.find("text_size(px(") {
            let after = &cursor[pos + "text_size(px(".len()..];
            if let Some(end) = after.find(')') {
                let expr = after[..end].trim();
                if let Ok(val) = expr.parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{name} contains forbidden UI font size < 15px: text_size(px({expr}))"
                    );
                }
            }
            cursor = after;
        }

        // 3. Zero raw main-transcript streaming token subscriptions.
        assert!(
            !src.contains("StreamTextDelta"),
            "{name} must not subscribe to raw main-transcript StreamTextDelta"
        );
    }
}

#[test]
fn scratchpad_direct_replace_and_save_replace_clear_annotations_and_references() {
    with_reactive_runtime(|| {
        let model = make_store_with_threads(
            vec![make_thread("thr-p1-1", "P1-1 替换清理会话", "正文")],
            Some("thr-p1-1"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        let (note_direct_id, note_save_id) = {
            let mut guard = ctrl.borrow_mut();
            let id1 = guard.scratchpad.create_note(
                Some("直接替换草稿".into()),
                Some("P1-1 替换清理会话".into()),
                1_000,
            );
            let _ = guard
                .scratchpad
                .edit_active_content("直接替换后的新正文".into(), 1_001);
            let _ = guard
                .scratchpad
                .attach_image_to_active(sample_image("img-new-1", "new1.png"), 1_002);

            let id2 = guard.scratchpad.create_note(
                Some("备份并替换草稿".into()),
                Some("P1-1 替换清理会话".into()),
                1_010,
            );
            let _ = guard
                .scratchpad
                .edit_active_content("备份并替换后的新正文".into(), 1_011);
            let _ = guard
                .scratchpad
                .attach_file_to_active(sample_file("Cargo.toml"), 1_012);
            (id1, id2)
        };

        let target = DraftTarget::Thread("thr-p1-1".to_owned());

        // Helper to seed composer with text + annotation + thread reference.
        let seed_composer = |text: &str| {
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-p1-1".to_owned()),
                    expected_version: None,
                    mutation: DraftMutation::SetText(text.to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-p1-1".to_owned()),
                    expected_version: None,
                    mutation: DraftMutation::UpsertAnnotation(DraftAnnotation::new(
                        "ann-old-1",
                        "a-1",
                        0..6,
                        "旧批注摘录",
                        "旧批注说明",
                    )),
                },
            );
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-p1-1".to_owned()),
                    expected_version: None,
                    mutation: DraftMutation::AttachReference(ThreadReference::local(
                        "thr-ref-1",
                        "引用会话",
                        HarnessKind::Codex,
                    )),
                },
            );
        };

        // 1. DirectReplace with text + annotation + reference -> MUST clear annotations & references!
        seed_composer("待丢弃的旧正文");
        let snap1 = ComposerContentSnapshot::capture_for_target(&ui, &target);
        assert_eq!(snap1.annotation_ids, vec!["ann-old-1".to_owned()]);
        assert_eq!(snap1.reference_uris.len(), 1);
        assert!(!snap1.is_empty());

        let attempt = ctrl.borrow_mut().scratchpad.request_send_note_to_composer(
            &note_direct_id,
            &snap1,
            target.clone(),
            2_000,
        );
        assert!(
            attempt.is_none(),
            "non-empty composer must open conflict modal"
        );

        let (intents, saved_prev) = ctrl
            .borrow_mut()
            .scratchpad
            .resolve_send_conflict(
                ScratchpadConflictResolution::DirectReplace,
                &snap1,
                Some("P1-1 替换清理会话".into()),
                2_100,
            )
            .expect("resolve DirectReplace");
        assert!(!saved_prev);
        for intent in intents {
            handle_intent(&ui, intent);
        }

        {
            let model = ui.model.borrow();
            assert_eq!(
                model.draft_payload_for(Some("thr-p1-1")).text,
                "直接替换后的新正文"
            );
            assert_eq!(model.draft_images_for(Some("thr-p1-1")).len(), 1);
            assert!(
                model.draft_annotations_for(Some("thr-p1-1")).is_empty(),
                "DirectReplace MUST clear prior draft annotations"
            );
            assert!(
                model.draft_references_for(Some("thr-p1-1")).is_empty(),
                "DirectReplace MUST clear prior draft references"
            );
        }

        // 2. SaveCurrentAndReplace with text + annotation + reference -> MUST back up old text AND clear annotations & references!
        seed_composer("需备份的旧输入框正文");
        let snap2 = ComposerContentSnapshot::capture_for_target(&ui, &target);
        assert_eq!(snap2.annotation_ids.len(), 1);
        assert_eq!(snap2.reference_uris.len(), 1);

        let attempt2 = ctrl.borrow_mut().scratchpad.request_send_note_to_composer(
            &note_save_id,
            &snap2,
            target.clone(),
            3_000,
        );
        assert!(attempt2.is_none());

        let (intents2, saved_prev2) = ctrl
            .borrow_mut()
            .scratchpad
            .resolve_send_conflict(
                ScratchpadConflictResolution::SaveCurrentAndReplace,
                &snap2,
                Some("P1-1 替换清理会话".into()),
                3_100,
            )
            .expect("resolve SaveCurrentAndReplace");
        assert!(saved_prev2);
        for intent in intents2 {
            handle_intent(&ui, intent);
        }

        {
            let model = ui.model.borrow();
            assert_eq!(
                model.draft_payload_for(Some("thr-p1-1")).text,
                "备份并替换后的新正文"
            );
            assert_eq!(model.draft_files_for(Some("thr-p1-1")).len(), 1);
            assert!(
                model.draft_annotations_for(Some("thr-p1-1")).is_empty(),
                "SaveCurrentAndReplace MUST clear prior draft annotations"
            );
            assert!(
                model.draft_references_for(Some("thr-p1-1")).is_empty(),
                "SaveCurrentAndReplace MUST clear prior draft references"
            );
        }
        assert!(
            ctrl.borrow()
                .scratchpad
                .notes
                .iter()
                .any(|n| n.content == "需备份的旧输入框正文"),
            "previous composer text must be backed up as a scratchpad note"
        );

        // 3. Empty scratchpad note cannot be sent (P2-8 backend guard).
        let empty_id = ctrl
            .borrow_mut()
            .scratchpad
            .create_note(Some("空草稿".into()), None, 4_000);
        assert!(
            ctrl.borrow_mut()
                .scratchpad
                .request_send_note_to_composer(
                    &empty_id,
                    &ComposerContentSnapshot::default(),
                    target,
                    4_100,
                )
                .is_none(),
            "empty scratchpad note must not replace composer"
        );
    });
}

#[test]
fn save_composer_to_scratchpad_preserves_composer_on_external_conflict_and_clears_on_success() {
    with_reactive_runtime(|| {
        let dir = temp_test_dir("save-composer-conflict");
        let store_path = dir.join("scratchpad_notes.json");

        let model = make_store_with_threads(
            vec![make_thread("thr-save-sp", "保存草稿会话", "正文")],
            Some("thr-save-sp"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(
            &cx,
            ScratchpadPersistence::with_file_path(store_path.clone()),
        );

        // Seed initial persisted scratchpad snapshot so `last_synced_fingerprint` is populated.
        {
            let mut guard = ctrl.borrow_mut();
            let _ = guard
                .scratchpad
                .edit_active_content("初始落盘内容".into(), 1_000);
            assert!(matches!(
                guard.scratchpad.flush_now(1_500),
                ScratchpadFlushOutcome::Saved { .. }
            ));
        }

        // External process modifies `scratchpad_notes.json` on disk.
        let external_snapshot = ScratchpadDiskSnapshot {
            active_note_id: Some("ext-1".to_owned()),
            notes: vec![ScratchpadNote {
                id: "ext-1".to_owned(),
                title: "外部改动".to_owned(),
                content: "外部写入的新内容".to_owned(),
                images: Vec::new(),
                files: Vec::new(),
                source_thread_title: None,
                created_at_ms: 1_000,
                updated_at_ms: 2_000,
            }],
        };
        std::fs::write(
            &store_path,
            external_snapshot.to_json_bytes().expect("serialize"),
        )
        .expect("external write");

        // User has unsent text in main composer and invokes `save_composer_to_scratchpad`.
        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-save-sp".to_owned()),
                expected_version: None,
                mutation: DraftMutation::SetText("绝不能丢失的主输入框正文".to_owned()),
            },
        );
        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "save_composer_to_scratchpad".to_owned(),
                payload: None,
            },
        );

        // P1-2 assertions: composer MUST NOT be cleared, no Success toast, conflict flag MUST be active!
        assert_eq!(
            ui.model
                .borrow()
                .draft_payload_for(Some("thr-save-sp"))
                .text,
            "绝不能丢失的主输入框正文",
            "external conflict MUST NOT clear the main composer"
        );
        assert!(ctrl.borrow().scratchpad.external_conflict.is_some());
        assert!(
            ui.overlays.borrow().scratchpad_conflict_open,
            "external conflict MUST arm overlays.scratchpad_conflict_open"
        );
        let toast = ui
            .toast
            .borrow()
            .current()
            .cloned()
            .expect("warning toast expected");
        assert_eq!(toast.tone, ToastTone::Warning);

        // Now resolve external conflict with KeepLocal, then verify a clean save clears composer text
        // while preserving annotations (baseline `clear_annotations_and_refs = false`).
        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "keep_local_scratchpad".to_owned(),
                payload: None,
            },
        );
        assert!(!ui.overlays.borrow().scratchpad_conflict_open);

        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-save-sp".to_owned()),
                expected_version: None,
                mutation: DraftMutation::UpsertAnnotation(DraftAnnotation::new(
                    "ann-keep",
                    "a-1",
                    0..4,
                    "保留批注",
                    "说明",
                )),
            },
        );
        handle_intent(
            &ui,
            UiIntent::Custom {
                domain: AUX_DOMAIN_ID,
                action: "save_composer_to_scratchpad".to_owned(),
                payload: None,
            },
        );

        assert_eq!(
            ui.model
                .borrow()
                .draft_payload_for(Some("thr-save-sp"))
                .text,
            "",
            "successful save_composer_to_scratchpad must clear composer text"
        );
        assert_eq!(
            ui.model
                .borrow()
                .draft_annotations_for(Some("thr-save-sp"))
                .len(),
            1,
            "save_composer_to_scratchpad preserves existing annotations (baseline parity)"
        );
        assert_eq!(
            ui.toast.borrow().current().map(|t| t.tone),
            Some(ToastTone::Success)
        );

        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn scratchpad_flush_now_detects_external_file_created_before_first_sync() {
    let dir = temp_test_dir("first-sync-conflict");
    let store_path = dir.join("scratchpad_notes.json");

    // Start before `store_path` exists -> `last_synced_fingerprint == None`.
    let mut mgr = ScratchpadManager::new(ScratchpadPersistence::with_file_path(store_path.clone()));
    assert!(mgr.last_synced_fingerprint.is_none());

    let _ = mgr.edit_active_content("本地首次编辑".into(), 1_000);
    assert!(mgr.dirty);

    // Another instance creates `store_path` externally before our first flush.
    let external = ScratchpadDiskSnapshot {
        active_note_id: Some("ext-first".to_owned()),
        notes: vec![ScratchpadNote {
            id: "ext-first".to_owned(),
            title: "外部新建".to_owned(),
            content: "外部进程率先创建的草稿".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: 900,
            updated_at_ms: 950,
        }],
    };
    std::fs::write(&store_path, external.to_json_bytes().expect("serialize"))
        .expect("write external file");

    // P2-1: flush_now MUST detect external conflict rather than silently overwriting!
    assert_eq!(
        mgr.flush_now(2_000),
        ScratchpadFlushOutcome::ExternalConflictDetected
    );
    assert!(mgr.external_conflict.is_some());
    let disk_after = mgr
        .persistence
        .read_disk()
        .expect("read")
        .expect("disk file");
    assert_eq!(
        disk_after.snapshot.notes[0].content,
        "外部进程率先创建的草稿"
    );

    // P2-2: when non-dirty and external writes empty notes array, reloading still preserves an active note.
    let _ = mgr
        .resolve_external_conflict(ScratchpadExternalConflictAction::ReloadFromDisk)
        .expect("reload");
    assert!(!mgr.dirty);
    let empty_disk = ScratchpadDiskSnapshot {
        active_note_id: None,
        notes: Vec::new(),
    };
    std::fs::write(&store_path, empty_disk.to_json_bytes().expect("serialize"))
        .expect("write empty disk");
    assert!(mgr.check_external_disk_change(3_000).expect("check"));
    assert_eq!(mgr.notes.len(), 1);
    assert!(mgr.active_note().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn btw_follow_up_retry_stop_close_and_observer_wrong_thread_drop() {
    with_reactive_runtime(|| {
        let model = make_store_with_threads(
            vec![make_thread("thr-flow", "多轮旁白会话", "初始上下文")],
            Some("thr-flow"),
        );
        let (ui, cx) = make_feature_ctx(model);
        let ctrl = install_with_persistence(&cx, ScratchpadPersistence::in_memory());

        // Palette commands registered by `install`.
        let cmd_ids: Vec<&str> = cx
            .ports
            .palette_commands
            .list()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(cmd_ids.contains(&"aux.open_btw"));
        assert!(cmd_ids.contains(&"aux.open_scratchpad"));
        assert!(cmd_ids.contains(&"aux.save_composer_to_scratchpad"));

        let scope = BtwOwnerScope::from_store(&ui.model.borrow());
        let owner_key = scope.storage_key();

        // 1. Start initial explain.
        let req1 = {
            let mut guard = ctrl.borrow_mut();
            guard.btw.ensure_session(&scope).queue_question_text = "第一轮提问".into();
            let model = ui.model.borrow();
            match guard
                .btw
                .start_explain(&scope, &model)
                .expect("start")
                .ask_command
                .expect("ask")
            {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected: {other:?}"),
            }
        };

        // Wrong thread_id arriving through real `reduce` -> `event_observer("aux-212")` is dropped!
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req1.clone(),
                thread_id: "thr-wrong".to_owned(),
                delta: "错误会话污染".to_owned(),
            },
        );
        assert_eq!(
            ctrl.borrow()
                .btw
                .session_for(&owner_key)
                .unwrap()
                .latest_assistant_conclusion(),
            None
        );

        // Fail turn 1 -> retry succeeds.
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainFinished {
                request_id: req1,
                thread_id: "thr-flow".to_owned(),
                ok: false,
                error: Some("临时超时".to_owned()),
            },
        );
        assert_eq!(
            ctrl.borrow()
                .btw
                .session_for(&owner_key)
                .unwrap()
                .last_error
                .as_deref(),
            Some("临时超时")
        );

        let req_retry = {
            let mut guard = ctrl.borrow_mut();
            let model = ui.model.borrow();
            match guard
                .btw
                .retry_explain(&owner_key, &model)
                .expect("retry")
                .ask_command
                .expect("ask")
            {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected: {other:?}"),
            }
        };
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req_retry.clone(),
                thread_id: "thr-flow".to_owned(),
                delta: "重试成功结论".to_owned(),
            },
        );
        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainFinished {
                request_id: req_retry,
                thread_id: "thr-flow".to_owned(),
                ok: true,
                error: None,
            },
        );
        assert_eq!(
            ctrl.borrow()
                .btw
                .session_for(&owner_key)
                .unwrap()
                .latest_assistant_conclusion()
                .as_deref(),
            Some("重试成功结论")
        );

        // 2. Follow-up turn -> stop mid-stream -> late delta dropped via observer.
        let req_follow = {
            let mut guard = ctrl.borrow_mut();
            guard
                .btw
                .session_for_mut(&owner_key)
                .unwrap()
                .follow_up_text = "第二轮追问".into();
            let model = ui.model.borrow();
            match guard
                .btw
                .submit_follow_up(&owner_key, &model)
                .expect("follow up")
                .ask_command
                .expect("ask")
            {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected: {other:?}"),
            }
        };
        let stopped_id = ctrl.borrow_mut().btw.stop_explain(&owner_key);
        assert_eq!(stopped_id.as_deref(), Some(req_follow.as_str()));

        dispatch_core_event_through_reducer(
            &ui,
            CoreEvent::BtwExplainDelta {
                request_id: req_follow,
                thread_id: "thr-flow".to_owned(),
                delta: "已停止后的迟到片段".to_owned(),
            },
        );
        assert_eq!(
            ctrl.borrow()
                .btw
                .session_for(&owner_key)
                .unwrap()
                .latest_assistant_conclusion()
                .as_deref(),
            Some("重试成功结论"),
            "late delta after stop_explain must be dropped"
        );

        // 3. Start another follow-up then close_and_clear -> cancels in-flight & resets to Queue.
        let req_close = {
            let mut guard = ctrl.borrow_mut();
            guard
                .btw
                .session_for_mut(&owner_key)
                .unwrap()
                .follow_up_text = "第三轮追问".into();
            let model = ui.model.borrow();
            match guard
                .btw
                .submit_follow_up(&owner_key, &model)
                .expect("follow up 2")
                .ask_command
                .expect("ask")
            {
                UiCommand::AskBtwSideExplain { request_id, .. } => request_id,
                other => panic!("unexpected: {other:?}"),
            }
        };
        let cancelled = ctrl.borrow_mut().btw.close_and_clear(&owner_key);
        assert_eq!(cancelled.as_deref(), Some(req_close.as_str()));
        let sess = ctrl.borrow().btw.session_for(&owner_key).unwrap().clone();
        assert_eq!(sess.mode, BtwPanelMode::Queue);
        assert!(sess.messages.is_empty());
        assert!(!sess.is_streaming());
    });
}
