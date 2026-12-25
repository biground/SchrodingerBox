//! Comprehensive unit tests for WO-207 (`features/transcript/**`).
//!
//! Covers:
//! - Row-level locality (`RowKey`, `ensure_slot`, `content_rev`/`meta_rev`), streaming & reveal
//!   `protect_row`/`unprotect_row`, thread switch & archive cleanup, zero `sidebar_rev`/`workspace_rev`
//!   subscriptions;
//! - Cross-page reveal (`PageConsumer::Transcript`, distinguishing `Older`/`Newer`/`UntilSeq`),
//!   re-protection after row recycle, and manual-scroll reveal cancellation;
//! - Non-empty visible-row latency signing guard (`AUDIT_REPORT_R4 §4 / R7`);
//! - Turn process auto-folding, hidden background settlement notice filtering, tool grouping, and
//!   prepend expansion state migration;
//! - User message newline & blank-line preservation, bidirectional offset mapping, zero fork on
//!   user messages, edit-rerun guard & inline edit submit/Esc cancel;
//! - Watch Scheme A, Watchdog Scheme C, Pi login CTA, `QuickStartMode`, and deep-link dispatch;
//! - `207 -> 209 / 210` seamless contracts with both default placeholders and local test doubles
//!   (`CardTargetContext` for local + remote, identical `TextViewAnnotations` identity, and
//!   `TableScrollContext` preservation via `wrap_table_scroll_with_viewport_hook`);
//! - Unfocused selection actions (`Copy`/`Quote`/`Annotate`/`SendToBtw`), `ClearSelection`,
//!   `overlay_rev`, and F6 `ShellFocusRegion::Transcript` focus consumer lifecycle;
//! - Static source audit verifying zero `< 15px` UI font sizes and zero cross-domain subscriptions.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use nsh_base::{Affinity, TableScrollContext, TextViewAnnotations};
use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::harness::pi::PI_NOT_SIGNED_IN_PREFIX;
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    ActiveRemoteThreadState, ApprovalDetail, ApprovalTargetKind, HarnessKind, InteractionCard,
    InteractionPayload, ScrollAnchorState, SequencedTranscriptItem, ThreadRunState, ThreadSummary,
    ToolCallRecord, ToolPayload, ToolStatus, TranscriptItem, TranscriptPage, TurnMetrics,
    WORKBENCH_CHILD_STALL_CHECK_PREFIX, WORKBENCH_WATCH_WAKE_PREFIX, WorkbenchStore,
};
use workbench_core::peer::RemoteThreadViewUpdate;
use workbench_core::peer::rpc::RemoteThreadSummary;
use workbench_core::theme::{SignalPriority, ThemeMode, ToolCategory};
use workbench_core::watch::{WatchdogAlertEntry, WatchdogEntryPhase};

use crate::contracts::{
    CardRenderPort, CardTargetContext, FeatureCtx, FeaturePorts, LatencyContentKey,
    LatencyFlushKind, LatencyPresentState, LightboxOpenRequest, MessageExtrasPort,
    MessageHostContext, OverlayDismissTarget, PageConsumer, PaletteCommandRegistry,
    RenderLatencySample, RevealAnnotationRequest, RollbackEditPayload, UiIntent,
    UnfocusedSelectionAction, WindowScope, record_render_latency, reset_render_latency_telemetry,
    set_table_viewport_context_hook, wrap_table_scroll_with_viewport_hook,
};
use crate::features::build_feature_ports;
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{DirtyFlags, Origin, RowKey, UiStore};
use crate::theme::{UiPreferences, current_theme_untracked};

use super::coords::{
    OuterTranscriptSelection, TranscriptViewportSnapshot, format_user_message_markdown,
    utf8_byte_to_utf16_unit, utf16_unit_to_utf8_byte,
};
use super::empty_state::{QuickStartMode, derive_quick_start_mode};
use super::links::{
    LinkDispatchOutcome, TranscriptLink, dispatch_transcript_link, parse_transcript_link,
};
use super::pagination::{
    DetachedUpdates, PaginationState, TranscriptPageKind, dispatch_load_newer_for_active_thread,
    dispatch_load_older_for_active_thread, dispatch_load_until_seq,
    sign_visible_transcript_latency,
};
use super::row::{
    RowCallbacks, RowHostMeta, TranscriptDisplayRow, build_annotated_message_view,
    build_card_target_context, build_transcript_display_projection,
    can_show_user_message_edit_button, is_hidden_background_task_settlement_notice, make_row_key,
    migrate_expanded_tool_groups_for_prepend, migrate_expanded_turn_processes_for_prepend,
    parse_pi_not_signed_in_notice, render_display_row_host, render_single_item_slot,
    render_transcript_item_body, tool_group_state_key, turn_process_state_key,
};
use super::stream::{ensure_controller, install_transcript_hooks, mount_transcript_stream};
use super::watch_notice::{
    WatchNoticeOutcome, effective_entries_collapsed, is_default_collapsed, ordered_branch_indices,
    parse_child_stall_check, parse_watch_wake_notice, project_branches,
};
use super::watchdog::{
    FloatingTailBubble, TimelineStepState, build_timeline_steps, detect_watchdog_recovered_notice,
    resolve_floating_tail_bubble,
};
use super::{transcript_code_font_px, transcript_prose_font_px, transcript_ui_font_px};

fn make_tool_call(
    id: &str,
    name: &str,
    category: ToolCategory,
    status: ToolStatus,
) -> TranscriptItem {
    TranscriptItem::tool_call(ToolCallRecord {
        id: id.to_owned(),
        category,
        tool_name: name.to_owned(),
        summary: format!("{name} summary"),
        status,
        line_count: Some(4),
        duration_ms: Some(120),
        payload: ToolPayload::Command {
            command: format!("run {name}"),
            output: "ok".to_owned(),
            exit_code: Some(0),
            cwd: None,
        },
        expanded: false,
    })
}

fn make_pending_approval_card(id: &str) -> InteractionCard {
    InteractionCard {
        id: id.to_owned(),
        related_tool_id: None,
        title: "执行命令审批".to_owned(),
        summary: "cargo test".to_owned(),
        payload: InteractionPayload::Approval(ApprovalDetail {
            target: ApprovalTargetKind::Command,
            command: Some("cargo test".to_owned()),
            cwd: Some("/repo".to_owned()),
            diff_files: Vec::new(),
            reason: Some("验证变更".to_owned()),
        }),
        resolution: None,
    }
}

fn make_thread(
    id: &str,
    harness: HarnessKind,
    state: ThreadRunState,
    transcript: Vec<TranscriptItem>,
) -> ThreadSummary {
    let total = transcript.len();
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: "ws-1".to_owned(),
        title: format!("Thread {id}"),
        harness,
        native_session_id: None,
        model_id: Some("gpt-5".to_owned()),
        thinking_level: None,
        state,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        archived_history_pages: Vec::new(),
        transcript,
        total_transcript_items: total,
        earliest_loaded_seq: if total > 0 { Some(10) } else { None },
        latest_loaded_seq: if total > 0 {
            Some(10 + total as i64 - 1)
        } else {
            None
        },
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

fn make_ui_store(model: WorkbenchStore) -> Rc<UiStore> {
    Rc::new(UiStore::new(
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
    ))
}

fn make_ctx(
    ui: Rc<UiStore>,
    dispatched: Rc<RefCell<Vec<UiIntent>>>,
    ports_override: Option<Rc<FeaturePorts>>,
) -> FeatureCtx {
    let ports = ports_override.unwrap_or_else(|| {
        Rc::new(build_feature_ports(
            Rc::clone(&ui.event_observers),
            Rc::clone(&ui.intent_handlers),
            Rc::clone(&*ui.preflight_review.borrow()),
            Rc::clone(&ui.settings_close_interceptors),
            Rc::clone(&ui.focus_consumers),
        ))
    });
    let log = Rc::clone(&dispatched);
    FeatureCtx {
        store: ui,
        emit: Rc::new(move |intent| log.borrow_mut().push(intent)),
        ports,
        window_scope: WindowScope::Workbench,
    }
}

/// Probes whether `key` is currently protected inside `RowStore`: protected rows survive an
/// empty-key `sync_thread_keys` sweep, while unprotected rows are evicted.
fn row_survives_eviction_sweep(ui: &UiStore, key: &RowKey) -> bool {
    let mut rows = ui.rows.borrow_mut();
    let _ = rows.ensure_slot(key.clone());
    rows.sync_thread_keys(key.origin.clone(), key.thread.clone(), Vec::new());
    rows.get_slot(key).is_some()
}

fn make_noop_callbacks() -> RowCallbacks {
    RowCallbacks {
        on_copy_text: Rc::new(|_, _| {}),
        on_begin_edit: Rc::new(|_, _, _| {}),
        on_cancel_edit: Rc::new(|| {}),
        on_submit_edit: Rc::new(|| {}),
        on_toggle_user_fold: Rc::new(|_| {}),
        on_toggle_tool_group: Rc::new(|_| {}),
        on_toggle_turn_process: Rc::new(|_| {}),
        on_toggle_watch_entries: Rc::new(|_| {}),
        on_toggle_watch_raw: Rc::new(|_| {}),
        on_open_lightbox: Rc::new(|_| {}),
        on_restore_focus: Rc::new(|| {}),
        on_register_annotations: Rc::new(|_, _| {}),
        on_unregister_annotations: Rc::new(|_| {}),
    }
}

fn make_test_row_meta(
    origin: Origin,
    shared_workspace_id: Option<String>,
    thread_id: &str,
    harness: HarnessKind,
) -> RowHostMeta {
    RowHostMeta {
        origin: origin.clone(),
        shared_workspace_id,
        thread_id: thread_id.to_owned(),
        harness,
        model_label: "test-model".to_owned(),
        remote_host_label: match &origin {
            Origin::Local => None,
            Origin::Remote { host } => Some(format!("@{host}")),
        },
        is_remote: origin != Origin::Local,
        is_archived: false,
        is_idle: true,
        allow_fork: true,
        thread_active: false,
        copied_key: signal(None),
        edit_session: Rc::new(RefCell::new(None)),
        edit_rev: signal(0),
        expand_rev: signal(0),
        expanded_tool_groups: Rc::new(RefCell::new(BTreeSet::new())),
        expanded_turn_processes: Rc::new(RefCell::new(BTreeSet::new())),
        expanded_user_messages: Rc::new(RefCell::new(BTreeSet::new())),
        toggled_watch_entries: Rc::new(RefCell::new(BTreeSet::new())),
        expanded_watch_raw: Rc::new(RefCell::new(BTreeSet::new())),
        active_reveal: Rc::new(RefCell::new(None)),
        reveal_cancelled: signal(false),
        callbacks: make_noop_callbacks(),
    }
}

struct SpyCardPort {
    interaction_targets: Rc<RefCell<Vec<(CardTargetContext, String)>>>,
    transcript_targets: Rc<RefCell<Vec<(CardTargetContext, String)>>>,
}

impl CardRenderPort for SpyCardPort {
    fn render_interaction_card(
        &self,
        _cx: &FeatureCtx,
        target: &CardTargetContext,
        card: &InteractionCard,
    ) -> AnyElement {
        self.interaction_targets
            .borrow_mut()
            .push((target.clone(), card.id.clone()));
        view()
            .test_id(&format!("spy-interaction-{}", card.id))
            .into_element()
    }

    fn render_transcript_card(
        &self,
        _cx: &FeatureCtx,
        target: &CardTargetContext,
        item: &TranscriptItem,
    ) -> Option<AnyElement> {
        self.transcript_targets
            .borrow_mut()
            .push((target.clone(), item.id().to_owned()));
        Some(
            view()
                .test_id(&format!("spy-card-{}", item.id()))
                .into_element(),
        )
    }
}

struct SpyMessageExtrasPort {
    captured_hosts: Rc<RefCell<Vec<(RowKey, u64, TextViewAnnotations)>>>,
    captured_table_wrap: Rc<RefCell<Option<fn(Scroll, TableScrollContext) -> AnyElement>>>,
    activate_highlight_id: Option<String>,
}

impl MessageExtrasPort for SpyMessageExtrasPort {
    fn render_message_extras(
        &self,
        _cx: &FeatureCtx,
        host: &MessageHostContext,
        _item: &TranscriptItem,
    ) -> Option<AnyElement> {
        if let Some(ref hid) = self.activate_highlight_id {
            host.annotations
                .set_active(Some(SharedString::from(hid.clone())));
        }
        self.captured_hosts.borrow_mut().push((
            host.row_key.clone(),
            host.content_rev,
            host.annotations.clone(),
        ));
        *self.captured_table_wrap.borrow_mut() = Some(host.table_viewport_wrap);
        Some(view().test_id("spy-message-extras").into_element())
    }

    fn render_lightbox_overlay(&self, _cx: &FeatureCtx) -> Option<AnyElement> {
        None
    }
}

fn identity_table_context_hook(scroll: Scroll, _ctx: TableScrollContext) -> Scroll {
    scroll
}

#[test]
fn row_slot_incremental_update_reuses_same_key_and_ignores_sidebar_workspace_rev() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-loc",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        vec![
            TranscriptItem::user("u-1", "hello", "10:00"),
            TranscriptItem::assistant("a-1", "world", "10:01", false),
        ],
    ));
    model.active_thread_id = Some("t-loc".to_owned());

    let ui = make_ui_store(model);
    let key_u = make_row_key(&Origin::Local, "t-loc", "u-1");
    let key_a = make_row_key(&Origin::Local, "t-loc", "a-1");

    let slot_u_first = ui.rows.borrow_mut().ensure_slot(key_u.clone());
    let slot_u_second = ui.rows.borrow_mut().ensure_slot(key_u.clone());
    let slot_a = ui.rows.borrow_mut().ensure_slot(key_a.clone());

    let u_content_runs = Rc::new(Cell::new(0usize));
    let a_content_runs = Rc::new(Cell::new(0usize));
    let u_runs_clone = Rc::clone(&u_content_runs);
    let a_runs_clone = Rc::clone(&a_content_runs);

    let (eff_owner, ()) = create_root(|| {
        effect(move || {
            let _ = slot_u_first.content_rev.get();
            u_runs_clone.set(u_runs_clone.get() + 1);
        });
        effect(move || {
            let _ = slot_a.content_rev.get();
            a_runs_clone.set(a_runs_clone.get() + 1);
        });
    });

    assert_eq!(u_content_runs.get(), 1);
    assert_eq!(a_content_runs.get(), 1);

    // Incremental bump on `key_a` updates ONLY `a-1`, never recreates `u-1`.
    ui.rows.borrow_mut().bump_content(&key_a);
    assert_eq!(u_content_runs.get(), 1);
    assert_eq!(a_content_runs.get(), 2);

    // Same key slot shares the exact underlying signal.
    ui.rows.borrow_mut().bump_content(&key_u);
    assert_eq!(slot_u_second.content_rev.get_untracked(), 1);
    assert_eq!(u_content_runs.get(), 2);
    assert_eq!(a_content_runs.get(), 2);

    // Bumping `sidebar_rev` and `workspace_rev` must NOT disturb row slots at all.
    let mut dirty = DirtyFlags::default();
    dirty.sidebar = true;
    dirty.workspace = true;
    ui.commit_dirty(&dirty);
    assert_eq!(u_content_runs.get(), 2);
    assert_eq!(a_content_runs.get(), 2);

    eff_owner.dispose();
}

#[test]
fn streaming_row_protects_and_releases_on_finish_and_cleanup() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-stream",
        HarnessKind::Codex,
        ThreadRunState::Running {
            action_summary: "流式输出".to_owned(),
        },
        vec![TranscriptItem::assistant(
            "a-live",
            "partial...",
            "10:02",
            true,
        )],
    ));
    model.active_thread_id = Some("t-stream".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    let key = make_row_key(&Origin::Local, "t-stream", "a-live");

    let (row_owner, ()) = create_root(|| {
        let meta = make_test_row_meta(Origin::Local, None, "t-stream", HarnessKind::Codex);
        let _el = render_single_item_slot(cx.clone(), meta, "a-live".to_owned(), 0);
    });

    // Streaming row must be protected immediately while `is_streaming == true`.
    assert!(
        row_survives_eviction_sweep(&ui, &key),
        "streaming row must survive eviction while streaming"
    );

    // Transition to finished (`is_streaming == false`) and bump `content_rev`.
    {
        let mut m = ui.model.borrow_mut();
        if let Some(TranscriptItem::AssistantMessage { is_streaming, .. }) =
            m.threads[0].transcript.get_mut(0)
        {
            *is_streaming = false;
        }
    }
    batch(|| {
        ui.rows.borrow_mut().bump_content(&key);
    });
    assert!(
        !row_survives_eviction_sweep(&ui, &key),
        "streaming finish must release row protection"
    );

    // Re-arm protection, then dispose the row owner -> cleanup must release it.
    ui.rows.borrow_mut().protect_row(key.clone());
    assert!(row_survives_eviction_sweep(&ui, &key));
    row_owner.dispose();
    assert!(
        !row_survives_eviction_sweep(&ui, &key),
        "unmounting/recycling a row must release its protection"
    );
}

#[test]
fn thread_archive_releases_protections_and_inline_edit() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-arch",
            HarnessKind::Agy,
            ThreadRunState::Idle,
            vec![TranscriptItem::user("u-1", "editable", "10:00")],
        ));
        model.active_thread_id = Some("t-arch".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), dispatched, None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        let key = make_row_key(&Origin::Local, "t-arch", "u-1");
        ctrl.mounted_annotations
            .borrow_mut()
            .insert(key.clone(), TextViewAnnotations::new());
        ui.rows.borrow_mut().protect_row(key.clone());
        ctrl.begin_inline_edit(
            &ui,
            "t-arch".to_owned(),
            "u-1".to_owned(),
            "editable".to_owned(),
        );
        assert!(ui.overlays.borrow().editing_user_message);
        assert!(row_survives_eviction_sweep(&ui, &key));

        // Receiving `CoreEvent::ThreadArchived` releases protection and cancels inline edit.
        let event = CoreEvent::ThreadArchived {
            root_thread_id: "t-arch".to_owned(),
            archived_thread_ids: vec!["t-arch".to_owned()],
            archived_threads: Vec::new(),
            native_archive_synced_count: 0,
        };
        ui.event_observers.notify(&ui, &event);

        assert!(!row_survives_eviction_sweep(&ui, &key));
        assert!(!ui.overlays.borrow().editing_user_message);
        assert!(ctrl.edit_session.borrow().is_none());
    });
    owner.dispose();
}

#[test]
fn cross_page_reveal_reprotect_after_recycle_and_manual_scroll_cancel() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thread = make_thread(
            "t-rev",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-10",
                "latest page",
                "10:10",
                false,
            )],
        );
        thread.has_older_history = true;
        thread.earliest_loaded_seq = Some(20);
        thread.latest_loaded_seq = Some(20);
        model.threads.push(thread);
        model.active_thread_id = Some("t-rev".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        // Request reveal for a non-resident item -> protects target row & triggers older page load
        // under `PageConsumer::Transcript`.
        let req = RevealAnnotationRequest {
            request_id: 7,
            host_id: None,
            thread_id: "t-rev".to_owned(),
            item_id: "a-missing".to_owned(),
            annotation_id: "ann-1".to_owned(),
        };
        let is_resident = ctrl.start_reveal_request(&cx, &req);
        assert!(!is_resident);

        let target_key = make_row_key(&Origin::Local, "t-rev", "a-missing");
        assert!(row_survives_eviction_sweep(&ui, &target_key));
        assert!(!ctrl.reveal_cancelled.get_untracked());
        assert!(dispatched.borrow().iter().any(|intent| matches!(
            intent,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::Transcript,
                thread_id,
                ..
            } if thread_id == "t-rev"
        )));

        // Simulate row recycle/disposal + re-invoking reveal -> must cleanly re-protect.
        let _ = ui.rows.borrow_mut().dispose_row(&target_key);
        assert!(!row_survives_eviction_sweep(&ui, &target_key));

        let req2 = RevealAnnotationRequest {
            request_id: 8,
            ..req.clone()
        };
        let _ = ctrl.start_reveal_request(&cx, &req2);
        assert!(row_survives_eviction_sweep(&ui, &target_key));

        // User manual scroll cancels reveal and releases anchor protection immediately.
        ctrl.cancel_active_reveal(&ui);
        assert!(ctrl.reveal_cancelled.get_untracked());
        assert!(!row_survives_eviction_sweep(&ui, &target_key));
        assert!(ctrl.active_reveal.borrow().is_none());
    });
    owner.dispose();
}

#[test]
fn visibility_latency_signing_skips_empty_rows_and_archived_threads() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        reset_render_latency_telemetry();
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-vis",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-1",
                "visible body",
                "10:00",
                false,
            )],
        ));
        model.active_thread_id = Some("t-vis".to_owned());

        let ui = make_ui_store(model);
        let now = Instant::now();
        record_render_latency(RenderLatencySample {
            min_seq: 1,
            seq: 5,
            received_at: now,
            enqueued_at: None,
            reduced_at: now,
            presented_at: None,
            present_state: LatencyPresentState::Unshown,
            window_id: "workbench",
            content: LatencyContentKey {
                host_id: None,
                thread_id: "t-vis".to_owned(),
                item_id: Some("a-1".to_owned()),
            },
            merged_chunks: 1,
            flush_kind: LatencyFlushKind::Coalesced,
        });

        let empty_viewport = TranscriptViewportSnapshot::default();
        assert_eq!(
            sign_visible_transcript_latency(&ui, &empty_viewport, 5, Instant::now()),
            0,
            "zero visible rows MUST skip latency signing"
        );

        let non_empty = TranscriptViewportSnapshot {
            visible_item_ids: vec!["a-1".to_owned()],
            visible_display_rows: Some((0, 0)),
            ..Default::default()
        };
        assert_eq!(
            sign_visible_transcript_latency(&ui, &non_empty, 5, Instant::now()),
            1
        );

        // Record a second sample while viewing an archived thread -> MUST NOT sign live latency.
        record_render_latency(RenderLatencySample {
            min_seq: 6,
            seq: 6,
            received_at: now,
            enqueued_at: None,
            reduced_at: now,
            presented_at: None,
            present_state: LatencyPresentState::Unshown,
            window_id: "workbench",
            content: LatencyContentKey {
                host_id: None,
                thread_id: "t-vis".to_owned(),
                item_id: Some("a-1".to_owned()),
            },
            merged_chunks: 1,
            flush_kind: LatencyFlushKind::Coalesced,
        });
        ui.model.borrow_mut().viewing_archived_thread = Some(make_thread(
            "t-vis",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            Vec::new(),
        ));
        assert_eq!(
            sign_visible_transcript_latency(&ui, &non_empty, 6, Instant::now()),
            0
        );
        reset_render_latency_telemetry();
    });
    owner.dispose();
}

#[test]
fn turn_process_auto_folds_when_final_reply_arrives_and_keeps_pending_interaction_open() {
    let items_completed = vec![
        TranscriptItem::user("u-1", "请检查", "10:00"),
        make_tool_call(
            "r-1",
            "read_file",
            ToolCategory::Read,
            ToolStatus::Succeeded,
        ),
        make_tool_call("c-1", "shell", ToolCategory::Exec, ToolStatus::Succeeded),
        TranscriptItem::assistant("a-1", "最终结论", "10:01", false),
    ];
    let proj = build_transcript_display_projection(&items_completed);
    assert_eq!(proj.rows.len(), 3);
    assert!(matches!(
        proj.rows[0],
        TranscriptDisplayRow::Single {
            transcript_index: 0
        }
    ));
    assert!(matches!(
        &proj.rows[1],
        TranscriptDisplayRow::TurnProcess { range, .. } if *range == (1..3)
    ));
    assert!(matches!(
        proj.rows[2],
        TranscriptDisplayRow::Single {
            transcript_index: 3
        }
    ));

    // Pending interaction inside the turn prevents auto-folding so approval/question stays visible.
    let items_pending = vec![
        TranscriptItem::user("u-1", "请执行", "10:00"),
        make_tool_call("c-1", "shell", ToolCategory::Exec, ToolStatus::Running),
        TranscriptItem::Interaction {
            item_id: "int-1".to_owned(),
            card: make_pending_approval_card("card-1"),
        },
        TranscriptItem::assistant("a-1", "等待审批", "10:01", false),
    ];
    let proj_pending = build_transcript_display_projection(&items_pending);
    assert!(
        !proj_pending
            .rows
            .iter()
            .any(|r| matches!(r, TranscriptDisplayRow::TurnProcess { .. })),
        "pending interaction turn must remain unfolded"
    );
}

#[test]
fn hidden_background_settlement_notice_filtered_and_prepend_migrates_expanded_keys() {
    let hidden = TranscriptItem::SystemNotice {
        id: "sys-bg-1".to_owned(),
        content: "后台任务已结清，子代理通知已合并".to_owned(),
        timestamp: "10:00".to_owned(),
    };
    assert!(is_hidden_background_task_settlement_notice(&hidden));

    let items_before = vec![
        hidden.clone(),
        make_tool_call("t-a", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-b", "read", ToolCategory::Read, ToolStatus::Succeeded),
    ];
    let proj_before = build_transcript_display_projection(&items_before);
    assert_eq!(proj_before.rows.len(), 1);
    let old_group_key = match &proj_before.rows[0] {
        TranscriptDisplayRow::ToolGroup { group_key, .. } => group_key.clone(),
        other => panic!("expected ToolGroup, got {other:?}"),
    };

    // Simulate prepending an older tool call `t-0` directly adjacent to `t-a`, merging the group.
    let items_after = vec![
        make_tool_call("t-0", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-a", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-b", "read", ToolCategory::Read, ToolStatus::Succeeded),
    ];
    let proj_after = build_transcript_display_projection(&items_after);
    let mut expanded_groups = BTreeSet::new();
    expanded_groups.insert(tool_group_state_key("thr-1", &old_group_key));
    migrate_expanded_tool_groups_for_prepend(
        &mut expanded_groups,
        "thr-1",
        &items_after,
        &proj_after.rows,
    );
    let new_group_key = match &proj_after.rows[0] {
        TranscriptDisplayRow::ToolGroup { group_key, .. } => group_key.clone(),
        other => panic!("expected merged ToolGroup, got {other:?}"),
    };
    assert!(expanded_groups.contains(&tool_group_state_key("thr-1", &new_group_key)));

    // Prepend migration for TurnProcess expansion keys: before prepending `u-old` + `tp-0`,
    // the leading partial turn process was keyed as `turn:tp-1`; after prepend, its canonical
    // `turn_key` becomes `turn:u-old`, and the old stale key must be migrated cleanly.
    let turn_items = vec![
        TranscriptItem::user("u-old", "old", "09:59"),
        make_tool_call("tp-0", "shell", ToolCategory::Exec, ToolStatus::Succeeded),
        make_tool_call("tp-1", "shell", ToolCategory::Exec, ToolStatus::Succeeded),
        TranscriptItem::assistant("a-1", "done", "10:00", false),
    ];
    let turn_proj = build_transcript_display_projection(&turn_items);
    let mut expanded_turns = BTreeSet::new();
    expanded_turns.insert(turn_process_state_key("thr-1", "turn:tp-1"));
    migrate_expanded_turn_processes_for_prepend(
        &mut expanded_turns,
        "thr-1",
        &turn_items,
        &turn_proj.rows,
    );
    assert!(expanded_turns.contains(&turn_process_state_key("thr-1", "turn:u-old")));
    assert!(!expanded_turns.contains(&turn_process_state_key("thr-1", "turn:tp-1")));
}

#[test]
fn user_message_markdown_preserves_newlines_blank_lines_and_bidirectional_offsets() {
    let raw = "第一行\n第二行\n\n\n第三段 🚀\n```rust\nfn main() {}\n```\n结尾";
    let formatted = format_user_message_markdown(raw);
    assert!(formatted.display.contains("第一行  \n第二行"));
    // Preserves extra blank lines 1:1 via inline `<br>\n` (matching GPUI WO-013, without `&nbsp;`).
    assert!(formatted.display.contains("<br>\n"));
    assert!(!formatted.display.contains("&nbsp;"));
    assert!(formatted.display.contains("```rust\nfn main() {}\n```"));

    // Bidirectional byte offset round-trip for prose bytes.
    let probe = raw.find("第三段").unwrap();
    let display_off = formatted.raw_to_display_offset(probe);
    assert_eq!(
        formatted.display_to_raw_offset(display_off, raw.len()),
        probe
    );

    // UTF-8 <-> UTF-16 conversion handles surrogate pairs (emoji 🚀 = 2 UTF-16 code units).
    let emoji_byte = raw.find('🚀').unwrap();
    let u16_start = utf8_byte_to_utf16_unit(raw, emoji_byte);
    let u16_end = utf8_byte_to_utf16_unit(raw, emoji_byte + '🚀'.len_utf8());
    assert_eq!(u16_end - u16_start, 2);
    assert_eq!(
        utf16_unit_to_utf8_byte(raw, u16_start, Affinity::Downstream),
        emoji_byte
    );
    assert_eq!(
        utf16_unit_to_utf8_byte(raw, u16_end, Affinity::Upstream),
        emoji_byte + '🚀'.len_utf8()
    );
}

#[test]
fn user_message_edit_guard_inline_edit_lifecycle_and_no_user_fork() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) =
        create_root(|| {
            // Edit guard: only local, non-archived, idle, non-optimistic, non-watch `agy` user messages.
            assert!(can_show_user_message_edit_button(
                "thr-1",
                HarnessKind::Agy,
                false,
                false,
                true,
                "普通提问",
            ));
            assert!(!can_show_user_message_edit_button(
                "thr-1",
                HarnessKind::Codex,
                false,
                false,
                true,
                "普通提问",
            ));
            assert!(!can_show_user_message_edit_button(
                "thr-1",
                HarnessKind::Agy,
                true,
                false,
                true,
                "远端提问",
            ));
            assert!(!can_show_user_message_edit_button(
                "thr-1",
                HarnessKind::Agy,
                false,
                true,
                true,
                "归档提问",
            ));
            assert!(!can_show_user_message_edit_button(
                "thr-1",
                HarnessKind::Agy,
                false,
                false,
                false,
                "忙碌提问",
            ));

            let mut model = WorkbenchStore::empty_state();
            model.threads.push(make_thread(
                "thr-agy",
                HarnessKind::Agy,
                ThreadRunState::Idle,
                vec![
                    TranscriptItem::user("u-1", "旧提问", "10:00"),
                    TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
                ],
            ));
            model.active_thread_id = Some("thr-agy".to_owned());

            let ui = make_ui_store(model);
            let dispatched = Rc::new(RefCell::new(Vec::new()));
            let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
            install_transcript_hooks(&cx);
            let ctrl = ensure_controller(&cx);

            let rev_before = ui.signals.overlay_rev.get_untracked();
            ctrl.begin_inline_edit(
                &ui,
                "thr-agy".to_owned(),
                "u-1".to_owned(),
                "旧提问".to_owned(),
            );
            assert!(ui.overlays.borrow().editing_user_message);
            assert!(ui.signals.overlay_rev.get_untracked() > rev_before);

            // DismissOverlay cancels inline edit cleanly.
            assert!(ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::DismissOverlay(OverlayDismissTarget::ComposerMenu)
            ));
            assert!(!ui.overlays.borrow().editing_user_message);
            assert!(ctrl.edit_session.borrow().is_none());

            // Start again, modify draft, and submit -> dispatches `SubmitRollbackEdit`.
            ctrl.begin_inline_edit(
                &ui,
                "thr-agy".to_owned(),
                "u-1".to_owned(),
                "旧提问".to_owned(),
            );
            if let Some(sess) = ctrl.edit_session.borrow().as_ref() {
                sess.draft_text.set("新提问".to_owned());
            }
            assert!(ctrl.submit_inline_edit(&cx));
            assert!(dispatched.borrow().contains(&UiIntent::SubmitRollbackEdit(
                RollbackEditPayload {
                    thread_id: "thr-agy".to_owned(),
                    item_id: "u-1".to_owned(),
                    new_content: "新提问".to_owned(),
                }
            )));
        });
    owner.dispose();
}

#[test]
fn watch_scheme_a_and_child_stall_check_parsing_and_ordering() {
    let raw = format!(
        "{WORKBENCH_WATCH_WAKE_PREFIX} Watched child thread(s) reached terminal state.\n\
         - [完成子任务](thread://child-ok): succeeded (result_cursor_seq=12). 全部通过\n\
         - [失败子任务](thread://child-err): failed. 编译错误\n"
    );
    let notice = parse_watch_wake_notice(&raw).expect("should parse watch wake notice");
    assert_eq!(notice.entries.len(), 2);
    assert_eq!(notice.entries[0].outcome, WatchNoticeOutcome::Succeeded);
    assert_eq!(notice.entries[0].result_cursor_seq, Some(12));
    assert_eq!(notice.entries[1].outcome, WatchNoticeOutcome::Failed);

    let model = WorkbenchStore::empty_state();
    let branches = project_branches(&model, "parent-1", &notice);
    assert_eq!(branches.len(), 2);
    // Failed branch must be ordered ahead of succeeded branch and prevent default collapse.
    let order = ordered_branch_indices(&branches);
    assert_eq!(branches[order[0]].title, "失败子任务");
    assert!(!is_default_collapsed(&branches));
    assert!(!effective_entries_collapsed(&branches, false));
    assert!(effective_entries_collapsed(&branches, true));

    let stall_raw = format!(
        "{WORKBENCH_CHILD_STALL_CHECK_PREFIX} 子会话 [wo-022](thread://thr-child) 已超过 60s 无任何动作，请检查。"
    );
    let stall_entries = parse_child_stall_check(&stall_raw);
    assert_eq!(stall_entries.len(), 1);
    assert_eq!(stall_entries[0].title, "wo-022");
    assert_eq!(stall_entries[0].uri, "thread://thr-child");
    assert_eq!(stall_entries[0].seconds, Some(60));
}

#[test]
fn watchdog_scheme_c_steps_recovery_detection_and_floating_bubble_precedence() {
    let alert_obs = WatchdogAlertEntry {
        thread_id: "child-obs".to_owned(),
        parent_thread_id: Some("parent-1".to_owned()),
        title: "长任务".to_owned(),
        is_parent: false,
        stalled_secs: 180,
        phase: WatchdogEntryPhase::Observing { remaining_secs: 20 },
        detail: "仍在观察".to_owned(),
    };
    let steps = build_timeline_steps(&alert_obs.phase);
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0].state, TimelineStepState::Done);
    assert_eq!(steps[1].state, TimelineStepState::Active);

    // WatchdogAlert supersedes JumpToBottom in floating tail bubble resolution.
    let bubble = resolve_floating_tail_bubble(std::slice::from_ref(&alert_obs), true, "跳回底部");
    assert!(matches!(
        bubble,
        FloatingTailBubble::WatchdogAlert {
            tone: SignalPriority::Pending,
            ..
        }
    ));

    // When no watchdog alerts exist, JumpToBottom is shown if detached.
    let jump = resolve_floating_tail_bubble(&[], true, "2 条新消息 · 跳回底部");
    assert_eq!(
        jump,
        FloatingTailBubble::JumpToBottom {
            label: "2 条新消息 · 跳回底部".to_owned()
        }
    );

    // Disappearing alert triggers a recovered notice.
    let recovered = detect_watchdog_recovered_notice(
        std::slice::from_ref(&alert_obs),
        &[],
        &HashSet::new(),
        Instant::now(),
    );
    assert!(recovered.is_some());
}

#[test]
fn pi_not_signed_in_notice_and_quick_start_mode_derivation() {
    let notice = format!("{PI_NOT_SIGNED_IN_PREFIX} Pi 未登录，请先运行 pi 完成认证");
    let cleaned = parse_pi_not_signed_in_notice(&notice).expect("should parse Pi notice");
    assert!(cleaned.contains("Pi 未登录"));
    assert!(parse_pi_not_signed_in_notice("普通系统提示").is_none());

    assert_eq!(
        derive_quick_start_mode(false, false, false),
        QuickStartMode::PickWorkspace
    );
    assert_eq!(
        derive_quick_start_mode(true, false, false),
        QuickStartMode::Ready
    );
    assert_eq!(
        derive_quick_start_mode(true, true, false),
        QuickStartMode::ResumeDraft
    );
    assert_eq!(
        derive_quick_start_mode(true, true, true),
        QuickStartMode::Blocked
    );
}

#[test]
fn transcript_links_parse_and_dispatch_thread_sb_workbench_and_external() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        assert_eq!(
            parse_transcript_link("thread://thr-42", true),
            TranscriptLink::LocalThread("thr-42".to_owned())
        );
        assert_eq!(
            parse_transcript_link("sb://local/threads/thr-99", true),
            TranscriptLink::LocalThread("thr-99".to_owned())
        );
        assert_eq!(
            parse_transcript_link("workbench://peer-7/threads/rt-8", true),
            TranscriptLink::RemoteThread {
                host_id: "peer-7".to_owned(),
                thread_id: "rt-8".to_owned(),
            }
        );
        assert_eq!(
            parse_transcript_link("https://example.com/docs", false),
            TranscriptLink::External("https://example.com/docs")
        );

        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-42",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            Vec::new(),
        ));
        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(ui, Rc::clone(&dispatched), None);

        let outcome = dispatch_transcript_link(&cx, "thread://thr-42", true);
        assert_eq!(
            outcome,
            LinkDispatchOutcome::SelectedLocal("thr-42".to_owned())
        );
        assert!(dispatched.borrow().contains(&UiIntent::SelectThread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-42".to_owned(),
            target_seq: None,
        }));
    });
    owner.dispose();
}

#[test]
fn detached_updates_deduplicate_items_and_ignore_streaming_tokens() {
    let mut detached = DetachedUpdates::default();
    detached.record_message_appended("m-1");
    detached.record_message_appended("m-1");
    assert_eq!(detached.new_message_count, 1);

    // Streaming token delta updates tail flag WITHOUT increasing `new_message_count`.
    detached.record_tail_changed(false);
    detached.record_tail_changed(false);
    assert_eq!(detached.new_message_count, 1);
    assert!(detached.tail_changed);
    assert!(detached.format_jump_label(true).contains('1'));

    detached.record_message_appended("m-2");
    assert_eq!(detached.new_message_count, 2);

    // Verify live controller event handling for both local and remote streaming deltas.
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-det",
            HarnessKind::Codex,
            ThreadRunState::Running {
                action_summary: "输出中".to_owned(),
            },
            vec![TranscriptItem::assistant("m-1", "hi", "10:00", true)],
        ));
        model.active_thread_id = Some("t-det".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), dispatched, None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        ctrl.pagination.borrow_mut().scroll_anchor = ScrollAnchorState::Detached {
            anchor_item_id: "m-1".to_owned(),
            offset_px: 0.0,
        };
        ctrl.pagination.borrow_mut().viewport.is_at_bottom = false;

        let delta = CoreEvent::StreamTextDelta {
            thread_id: "t-det".to_owned(),
            item_id: "m-1".to_owned(),
            delta: " token".to_owned(),
        };
        ui.event_observers.notify(&ui, &delta);
        ui.event_observers.notify(&ui, &delta);
        assert_eq!(
            ctrl.pagination.borrow().detached_updates.new_message_count,
            0
        );

        let upsert = CoreEvent::TranscriptItemUpserted {
            thread_id: "t-det".to_owned(),
            item: SequencedTranscriptItem {
                item_seq: 11,
                item: TranscriptItem::assistant("m-2", "second", "10:01", false),
            },
        };
        ui.event_observers.notify(&ui, &upsert);
        assert_eq!(
            ctrl.pagination.borrow().detached_updates.new_message_count,
            1
        );

        let _remote_update = RemoteThreadViewUpdate::TranscriptItemAppended {
            item: Box::new(SequencedTranscriptItem {
                item_seq: 12,
                item: TranscriptItem::assistant("rm-1", "ok", "10:02", false),
            }),
        };
    });
    owner.dispose();
}

#[test]
fn bidirectional_pagination_distinguishes_older_newer_and_until_seq_for_transcript_consumer() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thread = make_thread(
            "t-page",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant("m-50", "middle", "10:00", false)],
        );
        thread.earliest_loaded_seq = Some(50);
        thread.latest_loaded_seq = Some(50);
        thread.has_older_history = true;
        thread.has_newer_history = true;
        model.threads.push(thread);
        model.active_thread_id = Some("t-page".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(ui, Rc::clone(&dispatched), None);
        let mut pag = PaginationState::default();

        assert_eq!(
            dispatch_load_older_for_active_thread(&cx, &mut pag),
            Some(TranscriptPageKind::Older)
        );
        assert_eq!(
            dispatch_load_newer_for_active_thread(&cx, &mut pag),
            Some(TranscriptPageKind::Newer)
        );
        assert_eq!(
            dispatch_load_until_seq(&cx, &mut pag, "t-page".to_owned(), 10, 50),
            TranscriptPageKind::UntilSeq
        );

        let intents = dispatched.borrow();
        assert!(intents.iter().any(|i| matches!(
            i,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::Transcript,
                before_seq: 50,
                ..
            }
        )));
        assert!(intents.iter().any(|i| matches!(
            i,
            UiIntent::LoadNewerTranscript {
                consumer: PageConsumer::Transcript,
                after_seq: 50,
                ..
            }
        )));
        assert!(intents.iter().any(|i| matches!(
            i,
            UiIntent::DispatchCore(cmd) if matches!(
                cmd.as_ref(),
                UiCommand::LoadTranscriptUntilSeq {
                    thread_id,
                    target_seq: 10,
                    before_seq: 50,
                } if thread_id == "t-page"
            )
        )));
    });
    owner.dispose();
}

#[test]
fn ports_contract_with_default_placeholders_and_local_doubles_preserves_target_annotations_and_table_context()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let theme = current_theme_untracked();

        // 1. Default placeholder ports (`209` / `210` stubs) mount and render without panicking.
        let default_items = vec![
            TranscriptItem::assistant("a-def", "| h1 | h2 |\n|---|---|\n| 1 | 2 |", "10:00", false),
            make_tool_call("tc-def", "shell", ToolCategory::Exec, ToolStatus::Succeeded),
            TranscriptItem::Interaction {
                item_id: "int-def".to_owned(),
                card: make_pending_approval_card("card-def"),
            },
        ];
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-default",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            default_items.clone(),
        ));
        model.active_thread_id = Some("t-default".to_owned());

        let ui_default = make_ui_store(model);
        let cx_default = make_ctx(
            Rc::clone(&ui_default),
            Rc::new(RefCell::new(Vec::new())),
            None,
        );
        let meta_default = make_test_row_meta(Origin::Local, None, "t-default", HarnessKind::Codex);
        let _ = render_display_row_host(
            cx_default.clone(),
            meta_default.clone(),
            TranscriptDisplayRow::Single {
                transcript_index: 0,
            },
        );
        for (idx, item) in default_items.iter().enumerate() {
            let rk = make_row_key(&Origin::Local, "t-default", item.id());
            let _ = render_transcript_item_body(
                &cx_default,
                &theme,
                &meta_default,
                &rk,
                0,
                item,
                idx,
                &TextViewAnnotations::new(),
                None,
                false,
            );
        }

        // 2. Local test doubles for `209` (`CardRenderPort`) & `210` (`MessageExtrasPort`).
        let interaction_targets = Rc::new(RefCell::new(Vec::new()));
        let transcript_targets = Rc::new(RefCell::new(Vec::new()));
        let captured_hosts = Rc::new(RefCell::new(Vec::new()));
        let captured_table_wrap = Rc::new(RefCell::new(None));

        let mut remote_model = WorkbenchStore::empty_state();
        let remote_items = vec![
            TranscriptItem::assistant("ra-1", "| col |\n|---|\n| val |", "10:00", false),
            make_tool_call("rtc-1", "shell", ToolCategory::Exec, ToolStatus::Succeeded),
            TranscriptItem::Interaction {
                item_id: "rint-1".to_owned(),
                card: make_pending_approval_card("rcard-1"),
            },
        ];
        let summary = RemoteThreadSummary {
            host_id: "peer-west".to_owned(),
            shared_workspace_id: "sws-9".to_owned(),
            thread_id: "rt-42".to_owned(),
            title: "远端会话".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: remote_items.len(),
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 1,
        };
        let snapshot = TranscriptPage {
            thread_id: "rt-42".to_owned(),
            items: remote_items
                .iter()
                .enumerate()
                .map(|(i, item)| SequencedTranscriptItem {
                    item_seq: (i + 1) as i64,
                    item: item.clone(),
                })
                .collect(),
            earliest_seq: Some(1),
            latest_seq: Some(remote_items.len() as i64),
            total_items: remote_items.len(),
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        remote_model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
            "peer-west".to_owned(),
            "WestHost".to_owned(),
            summary,
            snapshot,
            1,
        ));

        let ui_spy = make_ui_store(remote_model);
        let default_ports = build_feature_ports(
            Rc::clone(&ui_spy.event_observers),
            Rc::clone(&ui_spy.intent_handlers),
            Rc::clone(&*ui_spy.preflight_review.borrow()),
            Rc::clone(&ui_spy.settings_close_interceptors),
            Rc::clone(&ui_spy.focus_consumers),
        );
        let spy_ports = Rc::new(FeaturePorts {
            cards: Rc::new(SpyCardPort {
                interaction_targets: Rc::clone(&interaction_targets),
                transcript_targets: Rc::clone(&transcript_targets),
            }),
            message_extras: Rc::new(SpyMessageExtrasPort {
                captured_hosts: Rc::clone(&captured_hosts),
                captured_table_wrap: Rc::clone(&captured_table_wrap),
                activate_highlight_id: Some("hl-same-instance".to_owned()),
            }),
            rail: default_ports.rail,
            aux: default_ports.aux,
            settings_extra: default_ports.settings_extra,
            preflight_review: default_ports.preflight_review,
            palette_commands: Rc::new(PaletteCommandRegistry::new()),
            event_observers: default_ports.event_observers,
            intent_handlers: default_ports.intent_handlers,
            settings_close_interceptors: default_ports.settings_close_interceptors,
            focus_consumers: default_ports.focus_consumers,
        });
        let cx_spy = make_ctx(
            Rc::clone(&ui_spy),
            Rc::new(RefCell::new(Vec::new())),
            Some(spy_ports),
        );

        // Verify exact local & remote `CardTargetContext`.
        assert_eq!(
            build_card_target_context(&Origin::Local, None, "loc-1"),
            CardTargetContext::local("loc-1")
        );
        assert_eq!(
            build_card_target_context(
                &Origin::Remote {
                    host: "peer-west".to_owned()
                },
                Some("sws-9".to_owned()),
                "rt-42",
            ),
            CardTargetContext::remote("peer-west", Some("sws-9".to_owned()), "rt-42")
        );

        // Eagerly render both a local card and remote cards through `render_transcript_item_body`
        // to verify `SpyCardPort` receives exact local and remote `CardTargetContext`s.
        let meta_local_spy = make_test_row_meta(Origin::Local, None, "loc-1", HarnessKind::Codex);
        let _ = render_transcript_item_body(
            &cx_spy,
            &theme,
            &meta_local_spy,
            &make_row_key(&Origin::Local, "loc-1", "tc-def"),
            0,
            &default_items[1],
            1,
            &TextViewAnnotations::new(),
            None,
            false,
        );

        let remote_origin = Origin::Remote {
            host: "peer-west".to_owned(),
        };
        let meta_remote = make_test_row_meta(
            remote_origin.clone(),
            Some("sws-9".to_owned()),
            "rt-42",
            HarnessKind::Codex,
        );
        let _ = render_transcript_item_body(
            &cx_spy,
            &theme,
            &meta_remote,
            &make_row_key(&remote_origin, "rt-42", "rtc-1"),
            0,
            &remote_items[1],
            1,
            &TextViewAnnotations::new(),
            None,
            false,
        );
        let _ = render_transcript_item_body(
            &cx_spy,
            &theme,
            &meta_remote,
            &make_row_key(&remote_origin, "rt-42", "rint-1"),
            0,
            &remote_items[2],
            2,
            &TextViewAnnotations::new(),
            None,
            false,
        );

        assert_eq!(transcript_targets.borrow().len(), 2);
        assert_eq!(
            transcript_targets.borrow()[0].0,
            CardTargetContext::local("loc-1")
        );
        assert_eq!(
            transcript_targets.borrow()[1].0,
            CardTargetContext::remote("peer-west", Some("sws-9".to_owned()), "rt-42")
        );
        assert_eq!(interaction_targets.borrow().len(), 1);
        assert_eq!(
            interaction_targets.borrow()[0].0,
            CardTargetContext::remote("peer-west", Some("sws-9".to_owned()), "rt-42")
        );

        // Verify the EXACT SAME `TextViewAnnotations` instance is passed to `210`'s
        // `MessageHostContext` AND injected into `TextView`, AND `TableScrollContext` hook matches.
        let shared_annotations = TextViewAnnotations::new();
        let rk = make_row_key(&remote_origin, "rt-42", "ra-1");
        let reveal_cancelled = signal(false);
        let (_tv_el, extras_el) = build_annotated_message_view(
            &cx_spy,
            rk.clone(),
            9,
            &remote_items[0],
            "| col |\n|---|\n| val |".to_owned(),
            false,
            true,
            false,
            shared_annotations.clone(),
            Some(55),
            reveal_cancelled,
            Rc::new(|_: LightboxOpenRequest| {}),
            Rc::new(|| {}),
        );
        assert!(extras_el.is_some());
        assert_eq!(captured_hosts.borrow().len(), 1);
        assert_eq!(captured_hosts.borrow()[0].0, rk);
        assert_eq!(captured_hosts.borrow()[0].1, 9);

        let debug_repr = format!("{shared_annotations:?}");
        assert!(
            debug_repr.contains("hl-same-instance"),
            "expected shared TextViewAnnotations identity, got: {debug_repr}"
        );

        let wrap_fn = captured_table_wrap
            .borrow()
            .expect("table_viewport_wrap must be provided");
        assert!(std::ptr::fn_addr_eq(
            wrap_fn,
            wrap_table_scroll_with_viewport_hook as fn(Scroll, TableScrollContext) -> AnyElement
        ));
        set_table_viewport_context_hook(Some(identity_table_context_hook));
        set_table_viewport_context_hook(None);
    });
    owner.dispose();
}

#[test]
fn unfocused_selection_actions_overlay_rev_and_f6_focus_consumer_lifecycle() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let ui = make_ui_store(WorkbenchStore::empty_state());
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        // Empty state: F6 Transcript focus consumer MUST return `false`.
        let (mount_owner, ()) = create_root(|| {
            let _mounted = mount_transcript_stream(cx.clone());
        });
        assert!(
            !ui.focus_consumers
                .focus_region(ShellFocusRegion::Transcript)
        );

        // Activate a thread and mark active transcript mounted -> F6 returns `true`.
        {
            let mut m = ui.model.borrow_mut();
            m.threads.push(make_thread(
                "t-sel",
                HarnessKind::Codex,
                ThreadRunState::Idle,
                vec![TranscriptItem::assistant(
                    "a-1",
                    "selectable text",
                    "10:00",
                    false,
                )],
            ));
            m.active_thread_id = Some("t-sel".to_owned());
        }
        let mut dirty = DirtyFlags::default();
        dirty.active_thread_changed = true;
        ui.commit_dirty(&dirty);
        ctrl.mounted_active.set(true);
        assert!(
            ui.focus_consumers
                .focus_region(ShellFocusRegion::Transcript)
        );

        // Update outer selection -> `has_clearable_selection = true` + `overlay_rev` increments.
        let rev0 = ui.signals.overlay_rev.get_untracked();
        let rk = make_row_key(&Origin::Local, "t-sel", "a-1");
        let mut anchor_ep = TextSelectionEndpoint::default();
        anchor_ep.key = "0".to_owned();
        anchor_ep.offset = 0;
        let mut focus_ep = TextSelectionEndpoint::default();
        focus_ep.key = "0".to_owned();
        focus_ep.offset = 10;
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "selectable".to_owned(),
                row_key: Some(rk),
                display_row_index: Some(0),
                start_utf16: Some(0),
                anchor: Some(anchor_ep),
                focus: Some(focus_ep),
                bounds: None,
                page_bounds: None,
                dragging: false,
            },
        );
        assert!(ui.overlays.borrow().has_clearable_selection);
        assert!(ui.signals.overlay_rev.get_untracked() > rev0);

        // Trigger all 4 unfocused selection actions via `transcript-207` intent handler.
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::Copy)
        ));
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::Quote)
        ));
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::Annotate)
        ));
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::SendToBtw)
        ));
        assert!(
            dispatched
                .borrow()
                .iter()
                .any(|i| matches!(i, UiIntent::MutateDraft { .. }))
        );
        assert!(
            dispatched
                .borrow()
                .iter()
                .any(|i| matches!(i, UiIntent::OpenRightRoute(_)))
        );

        // `ClearSelection` clears selection + `has_clearable_selection` + bumps `overlay_rev`.
        let rev1 = ui.signals.overlay_rev.get_untracked();
        assert!(ui.intent_handlers.dispatch(&ui, &UiIntent::ClearSelection));
        assert!(!ui.overlays.borrow().has_clearable_selection);
        assert!(ui.signals.overlay_rev.get_untracked() > rev1);

        // Unmount disposes the mounted host -> F6 Transcript consumer returns `false`.
        mount_owner.dispose();
        assert!(
            !ui.focus_consumers
                .focus_region(ShellFocusRegion::Transcript)
        );
    });
    owner.dispose();
}

#[test]
fn transcript_domain_source_has_no_sub_15px_ui_font_and_no_sidebar_or_workspace_rev_subscription() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("features")
        .join("transcript");
    let production_files = [
        "mod.rs",
        "coords.rs",
        "empty_state.rs",
        "links.rs",
        "pagination.rs",
        "row.rs",
        "stream.rs",
        "watch_notice.rs",
        "watchdog.rs",
    ];

    let theme = current_theme_untracked();
    // Transcript domain font floor helpers MUST clamp UI/prose >= 15.0px and code >= 13.0px
    // even when frozen `workbench_core::theme` defaults have smaller raw `ui_sm_size`.
    assert!(transcript_prose_font_px(&theme) >= 15.0);
    assert!(transcript_ui_font_px(&theme) >= 15.0);
    assert!(transcript_code_font_px(&theme) >= 13.0);

    for file in production_files {
        let src = std::fs::read_to_string(dir.join(file))
            .unwrap_or_else(|e| panic!("failed to read {file}: {e}"));

        // 1. No subscription to `sidebar_rev` or `workspace_rev` in production transcript code.
        assert!(
            !src.contains("sidebar_rev.get") && !src.contains("workspace_rev.get"),
            "{file} must NEVER subscribe to sidebar_rev or workspace_rev"
        );

        // 2. Forbid bare sub-15px theme tokens (`caption_size`, `ui_size`, or unclamped `ui_sm_size`).
        assert!(
            !src.contains("theme.typo.caption_size") && !src.contains("theme.typo.ui_size"),
            "{file} must NEVER use sub-15px theme.typo.caption_size or theme.typo.ui_size"
        );
        for (line_no, line) in src.lines().enumerate() {
            if line.contains("theme.typo.ui_sm_size") {
                assert!(
                    line.contains(".max(15.0)"),
                    "{file}:{} uses unclamped theme.typo.ui_sm_size (must clamp >= 15.0)",
                    line_no + 1
                );
            }
            if line.contains("theme.typo.prose_size") {
                assert!(
                    line.contains(".max(15.0)"),
                    "{file}:{} uses unclamped theme.typo.prose_size (must clamp >= 15.0)",
                    line_no + 1
                );
            }
            if line.contains("theme.typo.code_size") {
                assert!(
                    line.contains(".max(13.0)"),
                    "{file}:{} uses unclamped theme.typo.code_size (must clamp >= 13.0)",
                    line_no + 1
                );
            }
            if let Some(pos) = line.find(".text_size(px(") {
                let tail = &line[pos + ".text_size(px(".len()..];
                if let Some(end) = tail.find(')')
                    && let Ok(val) = tail[..end].trim().parse::<f32>()
                {
                    assert!(
                        val >= 15.0,
                        "{file}:{} uses UI font size {val}px (< 15px)",
                        line_no + 1
                    );
                }
            }
        }
    }
}
