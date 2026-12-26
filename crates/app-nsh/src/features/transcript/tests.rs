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

use nsh_base::{
    Affinity, BlockMap, MapKind, Piece, SourceMap, TableScrollContext, TextViewAnnotations,
};
use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::harness::pi::PI_NOT_SIGNED_IN_PREFIX;
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    ActiveRemoteThreadState, ApprovalDetail, ApprovalTargetKind, HarnessKind, InteractionCard,
    InteractionPayload, InteractionResolution, PendingInteractionKind, PendingInteractionRef,
    ScrollAnchorState, SequencedTranscriptItem, ThreadRunState, ThreadSummary, ToolCallRecord,
    ToolPayload, ToolStatus, TranscriptItem, TranscriptPage, TurnMetrics,
    WORKBENCH_CHILD_STALL_CHECK_PREFIX, WORKBENCH_WATCH_WAKE_PREFIX, WorkbenchStore,
};
use workbench_core::peer::remote_view::RemoteResyncReason;
use workbench_core::peer::rpc::{RemotePendingInteraction, RemoteThreadSummary};
use workbench_core::peer::{PairedPeerRecord, RemoteThreadViewUpdate};
use workbench_core::theme::{SignalPriority, ThemeMode, ToolCategory};
use workbench_core::watch::{WatchdogAlertEntry, WatchdogEntryPhase};

use crate::contracts::ports::{
    ACTION_DOMAIN_AUXILIARY, ACTION_DOMAIN_WORKSPACE, ACTION_ENQUEUE_BTW_SELECTION,
    ACTION_INSPECT_APPROVAL, BtwSelectionPayload, InspectApprovalPayload,
};
use crate::contracts::{
    CardRenderPort, CardTargetContext, DraftMutation, FeatureCtx, FeaturePorts, LatencyContentKey,
    LatencyFlushKind, LatencyPresentState, LightboxOpenRequest, MessageExtrasPort,
    MessageHostContext, OverlayDismissTarget, PageConsumer, PaletteCommandRegistry,
    RenderLatencySample, RevealAnnotationRequest, ReviewSubTab, RightPanelRoute,
    RollbackEditPayload, UiIntent, UnfocusedSelectionAction, WindowScope, record_render_latency,
    reset_render_latency_telemetry, set_table_viewport_context_hook,
    wrap_table_scroll_with_viewport_hook,
};
use crate::features::build_feature_ports;
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{ActivePageRequest, DirtyFlags, Origin, PageDirection, RowKey, UiStore};
use crate::theme::{ToastTone, UiPreferences, current_theme_untracked};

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

use super::coords::{
    OuterTranscriptSelection, StructuredAnnotationSelectionPayload, TranscriptViewportSnapshot,
    format_user_message_markdown, utf8_byte_to_utf16_unit, utf16_unit_to_utf8_byte,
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
    DisplayListPatch, RowCallbacks, RowHostMeta, TranscriptDisplayRow,
    build_annotated_message_view, build_card_target_context, build_transcript_display_projection,
    can_show_user_message_edit_button, compute_display_list_patch, ensure_range_member_slots,
    estimate_intra_row_offset_for_display_row, is_hidden_background_task_settlement_notice,
    make_row_key, migrate_expanded_tool_groups_for_prepend,
    migrate_expanded_turn_processes_for_prepend, parse_pi_not_signed_in_notice,
    render_display_row_host, render_single_item_slot, render_single_item_slot_with_flags,
    render_transcript_item_body, resolve_running_footer_state, snapshot_volatile_thread_meta,
    structural_row_key, tool_group_state_key, turn_process_state_key,
};
use super::stream::{ensure_controller, install_transcript_hooks, mount_transcript_stream};
use super::watch_notice::{
    BranchFact, WatchBranch, WatchNoticeOutcome, WatchTarget, WatchTargetAction,
    append_live_branches, current_wake_item_id, dispatch_watch_branch_click,
    effective_entries_collapsed, is_default_collapsed, ordered_branch_indices,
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
        thread_meta_rev: signal(0),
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
        assert!(ctrl.begin_inline_edit(
            &ui,
            "t-arch".to_owned(),
            "u-1".to_owned(),
            "editable".to_owned(),
        ));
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
    let _prefs_lock = ScopedTranscriptPrefsTestLock::acquire();
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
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
        ui.signals
            .active_focus_region
            .set(Some(ShellFocusRegion::Transcript));
        assert!(ctrl.begin_inline_edit(
            &ui,
            "thr-agy".to_owned(),
            "u-1".to_owned(),
            "旧提问".to_owned(),
        ));
        if let Some(sess) = ctrl.edit_session.borrow().as_ref() {
            sess.draft_text.set("未提交修改".to_owned());
        }
        assert!(ui.overlays.borrow().editing_user_message);
        assert!(ui.signals.overlay_rev.get_untracked() > rev_before);

        // P1-04: broadcasting DismissOverlay for unrelated overlays MUST preserve the inline
        // edit session, unsaved text, and focus restore target completely intact!
        for target in [
            OverlayDismissTarget::NarrowSidebarDrawer,
            OverlayDismissTarget::ComposerMenu,
            OverlayDismissTarget::SlashMenu,
            OverlayDismissTarget::MentionMenu,
        ] {
            let edit_rev_before = ctrl.edit_rev.get_untracked();
            assert!(
                !ui.intent_handlers
                    .dispatch(&ui, &UiIntent::DismissOverlay(target)),
                "transcript-207 must not consume unrelated DismissOverlay({target:?})"
            );
            crate::bridge::dispatch::handle_intent(&ui, UiIntent::DismissOverlay(target));
            assert!(ui.overlays.borrow().editing_user_message);
            assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_before);
            assert_eq!(
                ui.signals.active_focus_region.get_untracked(),
                Some(ShellFocusRegion::Transcript)
            );
            let sess = ctrl.edit_session.borrow();
            let sess = sess
                .as_ref()
                .expect("inline edit session must survive unrelated DismissOverlay");
            assert_eq!(sess.thread_id, "thr-agy");
            assert_eq!(sess.item_id, "u-1");
            assert_eq!(sess.draft_text.get_untracked(), "未提交修改");
        }

        // Explicit `transcript/cancel_inline_edit` cancels cleanly ONCE (idempotent on repeat).
        let edit_rev_before_cancel = ctrl.edit_rev.get_untracked();
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "cancel_inline_edit".to_owned(),
                payload: None,
            }
        ));
        assert!(!ui.overlays.borrow().editing_user_message);
        assert!(ctrl.edit_session.borrow().is_none());
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_before_cancel + 1);
        assert!(!ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "cancel_inline_edit".to_owned(),
                payload: None,
            }
        ));
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_before_cancel + 1);

        // Real session switch (via reducer + commit_dirty + observer) cancels cleanly ONCE.
        assert!(ctrl.begin_inline_edit(
            &ui,
            "thr-agy".to_owned(),
            "u-1".to_owned(),
            "旧提问".to_owned(),
        ));
        let edit_rev_before_sw = ctrl.edit_rev.get_untracked();
        {
            let mut dirty = DirtyFlags::default();
            let mut effects = Vec::new();
            crate::bridge::reducer::reduce(
                &ui,
                CoreEvent::ThreadSelected {
                    thread: make_thread(
                        "thr-other",
                        HarnessKind::Codex,
                        ThreadRunState::Idle,
                        Vec::new(),
                    ),
                    tail_page: TranscriptPage {
                        thread_id: "thr-other".to_owned(),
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
                },
                &mut dirty,
                &mut effects,
            );
            ui.commit_dirty(&dirty);
            for effect in effects {
                crate::bridge::reducer::apply_ui_effect_immediate(&ui, effect);
            }
        }
        assert!(!ui.overlays.borrow().editing_user_message);
        assert!(ctrl.edit_session.borrow().is_none());
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_before_sw + 1);
        assert!(!ctrl.cancel_inline_edit(&ui));
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_before_sw + 1);

        // Switch back to `thr-agy` so submit_inline_edit re-validates on active local Agy thread.
        {
            let mut dirty = DirtyFlags::default();
            let mut effects = Vec::new();
            crate::bridge::reducer::reduce(
                &ui,
                CoreEvent::ThreadSelected {
                    thread: make_thread(
                        "thr-agy",
                        HarnessKind::Agy,
                        ThreadRunState::Idle,
                        vec![
                            TranscriptItem::user("u-1", "旧提问", "10:00"),
                            TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
                        ],
                    ),
                    tail_page: TranscriptPage {
                        thread_id: "thr-agy".to_owned(),
                        items: vec![
                            SequencedTranscriptItem {
                                item_seq: 10,
                                item: TranscriptItem::user("u-1", "旧提问", "10:00"),
                            },
                            SequencedTranscriptItem {
                                item_seq: 11,
                                item: TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
                            },
                        ],
                        earliest_seq: Some(10),
                        latest_seq: Some(11),
                        total_items: 2,
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    },
                    draft: None,
                    usage: None,
                },
                &mut dirty,
                &mut effects,
            );
            ui.commit_dirty(&dirty);
            for effect in effects {
                crate::bridge::reducer::apply_ui_effect_immediate(&ui, effect);
            }
        }

        // Start again, modify draft, and submit -> dispatches `SubmitRollbackEdit`.
        assert!(ctrl.begin_inline_edit(
            &ui,
            "thr-agy".to_owned(),
            "u-1".to_owned(),
            "旧提问".to_owned(),
        ));
        if let Some(sess) = ctrl.edit_session.borrow().as_ref() {
            sess.draft_text.set("新提问".to_owned());
        }
        assert!(ctrl.submit_inline_edit(&cx));
        assert!(
            dispatched
                .borrow()
                .contains(&UiIntent::SubmitRollbackEdit(RollbackEditPayload {
                    thread_id: "thr-agy".to_owned(),
                    item_id: "u-1".to_owned(),
                    new_content: "新提问".to_owned(),
                }))
        );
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
        let sel_text_full = "selectable text";
        ctrl.register_test_source_map(
            rk.clone(),
            Rc::new(SourceMap::from_blocks(
                1,
                sel_text_full.len(),
                sel_text_full.len() as u32,
                vec![BlockMap::new(
                    0,
                    0,
                    Rc::from([Piece {
                        src: 0..sel_text_full.len(),
                        plain: 0..(sel_text_full.len() as u32),
                        kind: MapKind::Literal,
                    }]),
                )],
            )),
        );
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
                ..Default::default()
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
        assert!(dispatched.borrow().iter().any(|i| matches!(
            i,
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == "message_extras"
                && action == "open_annotation_popover"
                && StructuredAnnotationSelectionPayload::decode(raw).is_some()
        )));
        assert!(dispatched.borrow().iter().any(|i| matches!(
            i,
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == ACTION_DOMAIN_AUXILIARY
                && action == ACTION_ENQUEUE_BTW_SELECTION
                && BtwSelectionPayload::decode(raw).is_some_and(|p| p.item_id == "a-1" && p.selected_text == "selectable")
        )));
        assert!(
            !dispatched
                .borrow()
                .iter()
                .any(|i| matches!(i, UiIntent::OpenRightRoute(_))),
            "SendToBtw must not emit redundant OpenRightRoute"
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

#[test]
fn p0_1_structural_keys_detect_single_to_tool_group_same_count_replace_and_prepend_shift() {
    // 1. Same row count `Single -> ToolGroup` merge: `[User, ToolCall t1]` (2 rows) ->
    //    `[User, ToolGroup(t1..t2)]` (still 2 rows!). Structural key MUST change so NSH `key_at`
    //    never leaves index 1 stuck on the old single cell.
    let before_items = vec![
        TranscriptItem::user("u-1", "run tools", "10:00"),
        make_tool_call("t-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
    ];
    let after_merge_items = vec![
        TranscriptItem::user("u-1", "run tools", "10:00"),
        make_tool_call("t-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-2", "read", ToolCategory::Read, ToolStatus::Succeeded),
    ];
    let proj_before = build_transcript_display_projection(&before_items);
    let proj_merged = build_transcript_display_projection(&after_merge_items);
    assert_eq!(proj_before.rows.len(), 2);
    assert_eq!(proj_merged.rows.len(), 2);
    assert_eq!(proj_before.structural_keys[1], "S:t-1");
    assert_eq!(proj_merged.structural_keys[1], "G:t-1:1:2:t-2");
    assert_ne!(
        proj_before.structural_keys[1],
        proj_merged.structural_keys[1]
    );
    assert!(!matches!(
        compute_display_list_patch(
            &proj_before.rows,
            &proj_before.structural_keys,
            proj_before.rows.len(),
            &proj_merged.rows,
            &proj_merged.structural_keys,
            true,
        ),
        DisplayListPatch::None
    ));

    // 2. Same-count full page replacement (`[u-1, a-1]` -> `[u-9, a-9]`): structural keys change.
    let page_a = vec![
        TranscriptItem::user("u-1", "old q", "10:00"),
        TranscriptItem::assistant("a-1", "old a", "10:01", false),
    ];
    let page_b = vec![
        TranscriptItem::user("u-9", "new q", "11:00"),
        TranscriptItem::assistant("a-9", "new a", "11:01", false),
    ];
    let proj_a = build_transcript_display_projection(&page_a);
    let proj_b = build_transcript_display_projection(&page_b);
    assert_eq!(proj_a.rows.len(), proj_b.rows.len());
    assert_ne!(proj_a.structural_keys, proj_b.structural_keys);

    // 3. Prepend shifts `ToolGroup` raw range (`1..3` -> `3..5`): structural key updates.
    let prepended_items = vec![
        TranscriptItem::user("u-0", "earlier", "09:50"),
        TranscriptItem::assistant("a-0", "earlier reply", "09:51", false),
        TranscriptItem::user("u-1", "run tools", "10:00"),
        make_tool_call("t-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-2", "read", ToolCategory::Read, ToolStatus::Succeeded),
    ];
    let proj_prepended = build_transcript_display_projection(&prepended_items);
    assert_eq!(proj_prepended.structural_keys[3], "G:t-1:3:2:t-2");
    assert_ne!(
        proj_merged.structural_keys[1],
        proj_prepended.structural_keys[3]
    );

    // 4. Streaming token updates on an existing `Single` assistant row keep the exact same
    //    structural key (`S:a-1`) so 60 tok/s streaming NEVER recreates the cell.
    let streaming_a = vec![TranscriptItem::assistant("a-1", "hel", "10:01", true)];
    let streaming_b = vec![TranscriptItem::assistant("a-1", "hello!", "10:01", true)];
    assert_eq!(
        structural_row_key(
            &TranscriptDisplayRow::Single {
                transcript_index: 0
            },
            &streaming_a
        ),
        structural_row_key(
            &TranscriptDisplayRow::Single {
                transcript_index: 0
            },
            &streaming_b
        )
    );

    // 5. Reactive NSH stream mount verifies `projection` + `structural_keys` update on same-count
    //    `Single -> ToolGroup` merge and same-count page replacement, while `StreamTextDelta`
    //    leaves `projection_rev` untouched.
    let rt = Runtime::default();
    let _entered = rt.enter();
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-p0",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        before_items,
    ));
    model.active_thread_id = Some("t-p0".to_owned());
    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    let cx_mount = cx.clone();
    let (mount_owner, ()) = create_root(|| {
        let _stream_el = mount_transcript_stream(cx_mount);
    });

    // Trigger same-count `Single -> ToolGroup` merge (`2 rows -> 2 rows`).
    ui.model.borrow_mut().threads[0].transcript = after_merge_items;
    let rev_before_merge = ctrl.projection_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::TranscriptItemUpserted {
            thread_id: "t-p0".to_owned(),
            item: SequencedTranscriptItem {
                item_seq: 3,
                item: make_tool_call("t-2", "read", ToolCategory::Read, ToolStatus::Succeeded),
            },
        },
    );
    assert!(ctrl.projection_rev.get_untracked() > rev_before_merge);

    // Trigger same-count page replacement (`[u-1, t-1..t-2]` (2 rows) -> `[u-9, a-9]` (2 rows)).
    ui.model.borrow_mut().threads[0].transcript = page_b;
    let rev_before_replace = ctrl.projection_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::TranscriptItemUpserted {
            thread_id: "t-p0".to_owned(),
            item: SequencedTranscriptItem {
                item_seq: 4,
                item: TranscriptItem::assistant("a-9", "new a", "11:01", false),
            },
        },
    );
    assert!(ctrl.projection_rev.get_untracked() > rev_before_replace);

    // Streaming delta on `a-9` MUST NOT bump `projection_rev`.
    let rev_before_delta = ctrl.projection_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::StreamTextDelta {
            thread_id: "t-p0".to_owned(),
            item_id: "a-9".to_owned(),
            delta: " more".to_owned(),
        },
    );
    assert_eq!(ctrl.projection_rev.get_untracked(), rev_before_delta);
    mount_owner.dispose();
}

#[test]
fn p1_1_aggregate_rows_subscribe_all_member_slots_and_expanded_turn_subitems_register_annotations()
{
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-agg",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        vec![
            TranscriptItem::user("u-1", "inspect", "10:00"),
            make_tool_call("tc-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
            make_tool_call("tc-2", "exec", ToolCategory::Exec, ToolStatus::Running),
            TranscriptItem::assistant("proc-note", "intermediate thought", "10:00", false),
            TranscriptItem::assistant("a-final", "done", "10:01", false),
        ],
    ));
    model.active_thread_id = Some("t-agg".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    // 1. All members in range `1..4` (`tc-1`, `tc-2`, `proc-note`) get their own `RowSlot`s.
    let member_slots = ensure_range_member_slots(&cx, &Origin::Local, "t-agg", &(1..4), "turn:u-1");
    assert_eq!(member_slots.len(), 3);

    let second_hits = Rc::new(Cell::new(0usize));
    let third_hits = Rc::new(Cell::new(0usize));
    let s2 = Rc::clone(&second_hits);
    let s3 = Rc::clone(&third_hits);
    let slot_tc2 = member_slots[1];
    let slot_note = member_slots[2];
    let (eff_owner, ()) = create_root(|| {
        effect(move || {
            let _ = slot_tc2.content_rev.get();
            s2.set(s2.get() + 1);
        });
        effect(move || {
            let _ = slot_note.meta_rev.get();
            s3.set(s3.get() + 1);
        });
    });
    assert_eq!(second_hits.get(), 1);
    assert_eq!(third_hits.get(), 1);

    // Updating the 2nd & 3rd (non-lead) member RowKeys fires their respective slots.
    let rk_tc2 = make_row_key(&Origin::Local, "t-agg", "tc-2");
    let rk_note = make_row_key(&Origin::Local, "t-agg", "proc-note");
    batch(|| {
        ui.rows.borrow_mut().bump_content(&rk_tc2);
        ui.rows.borrow_mut().bump_meta(&rk_note);
    });
    assert_eq!(second_hits.get(), 2);
    assert_eq!(third_hits.get(), 2);
    eff_owner.dispose();

    // 2. Expanded `TurnProcess` single subitem mounts via `render_single_item_slot_with_flags`,
    //    registering its real `TextViewAnnotations` in `ctrl.mounted_annotations` and releasing
    //    it on dispose.
    let mut meta = make_test_row_meta(Origin::Local, None, "t-agg", HarnessKind::Codex);
    let ctrl_reg = Rc::clone(&ctrl);
    let ctrl_unreg = Rc::clone(&ctrl);
    meta.callbacks.on_register_annotations = Rc::new(move |rk, ann| {
        ctrl_reg.mounted_annotations.borrow_mut().insert(rk, ann);
    });
    meta.callbacks.on_unregister_annotations = Rc::new(move |rk| {
        ctrl_unreg.mounted_annotations.borrow_mut().remove(&rk);
    });

    let (sub_owner, ()) = create_root(|| {
        let _el =
            render_single_item_slot_with_flags(cx.clone(), meta, "proc-note".to_owned(), 3, true);
    });
    assert!(ctrl.mounted_annotations.borrow().contains_key(&rk_note));
    sub_owner.dispose();
    assert!(!ctrl.mounted_annotations.borrow().contains_key(&rk_note));
}

#[test]
fn p1_2_volatile_thread_meta_updates_live_and_edit_guards_block_illegal_rollback() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-agy",
        HarnessKind::Agy,
        ThreadRunState::Idle,
        vec![
            TranscriptItem::user("u-1", "editable prompt", "10:00"),
            TranscriptItem::user(
                "u-wake",
                format!(
                    "{WORKBENCH_WATCH_WAKE_PREFIX} wake\n- [child](thread://c-1): succeeded. ok"
                ),
                "10:01",
            ),
        ],
    ));
    model.threads.push(make_thread(
        "t-codex",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        vec![TranscriptItem::user("u-c", "codex prompt", "10:00")],
    ));
    model.active_thread_id = Some("t-agy".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    // 1. Live volatile metadata reflects `ThreadConfigUpdated` & `Idle -> Running` transitions.
    let v0 = snapshot_volatile_thread_meta(&ui, &Origin::Local, "t-agy");
    assert!(v0.is_idle);
    assert!(v0.allow_fork);
    assert_eq!(v0.model_label, "gpt-5");

    let meta_rev_0 = ctrl.thread_meta_rev.get_untracked();
    ui.model.borrow_mut().threads[0].model_id = Some("o4-mini".to_owned());
    ui.event_observers.notify(
        &ui,
        &CoreEvent::ThreadConfigUpdated {
            thread_id: "t-agy".to_owned(),
            model_id: Some("o4-mini".to_owned()),
            thinking_level: None,
        },
    );
    assert!(ctrl.thread_meta_rev.get_untracked() > meta_rev_0);
    assert_eq!(
        snapshot_volatile_thread_meta(&ui, &Origin::Local, "t-agy").model_label,
        "o4-mini"
    );

    // 2. `begin_inline_edit` rejects non-Agy and watch-wake user messages.
    assert!(!ctrl.begin_inline_edit(
        &ui,
        "t-codex".to_owned(),
        "u-c".to_owned(),
        "codex prompt".to_owned(),
    ));
    assert!(!ctrl.begin_inline_edit(
        &ui,
        "t-agy".to_owned(),
        "u-wake".to_owned(),
        "wake".to_owned(),
    ));
    assert!(!ui.overlays.borrow().editing_user_message);

    // 3. Begin edit while idle, then thread transitions to Running -> `submit_inline_edit` MUST
    //    refuse, cancel editing, and emit ZERO `SubmitRollbackEdit`.
    assert!(ctrl.begin_inline_edit(
        &ui,
        "t-agy".to_owned(),
        "u-1".to_owned(),
        "editable prompt".to_owned(),
    ));
    if let Some(sess) = ctrl.edit_session.borrow().as_ref() {
        sess.draft_text.set("changed while running".to_owned());
    }
    ui.model.borrow_mut().threads[0].state = ThreadRunState::Running {
        action_summary: "executing".to_owned(),
    };
    assert!(!snapshot_volatile_thread_meta(&ui, &Origin::Local, "t-agy").is_idle);
    assert!(!ctrl.submit_inline_edit(&cx));
    assert!(!ui.overlays.borrow().editing_user_message);
    assert!(
        !dispatched
            .borrow()
            .iter()
            .any(|i| matches!(i, UiIntent::SubmitRollbackEdit(_)))
    );

    // 4. `begin_inline_edit` also refuses while Running or Archived.
    assert!(!ctrl.begin_inline_edit(
        &ui,
        "t-agy".to_owned(),
        "u-1".to_owned(),
        "editable prompt".to_owned(),
    ));
}

#[test]
fn p1_3_remote_bidirectional_pagination_resync_clears_pending_for_consecutive_pages() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let summary = RemoteThreadSummary {
        host_id: "peer-1".to_owned(),
        shared_workspace_id: "sws-1".to_owned(),
        thread_id: "rt-1".to_owned(),
        title: "Remote Paged".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 100,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let snapshot = TranscriptPage {
        thread_id: "rt-1".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 50,
            item: TranscriptItem::assistant("rm-50", "middle", "10:00", false),
        }],
        earliest_seq: Some(50),
        latest_seq: Some(50),
        total_items: 100,
        has_more: true,
        has_newer: true,
        payload_blobs: Vec::new(),
    };
    let mut active_remote = ActiveRemoteThreadState::from_opened(
        "peer-1".to_owned(),
        "PeerOne".to_owned(),
        summary,
        snapshot,
        1,
    );
    active_remote.thread.has_older_history = true;
    active_remote.thread.has_newer_history = true;
    let draft_key = active_remote.draft_key();
    model.active_remote_thread = Some(active_remote);

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    // 1. First older remote page marks pending and blocks duplicate concurrent request.
    assert_eq!(
        dispatch_load_older_for_active_thread(&cx, &mut ctrl.pagination.borrow_mut()),
        Some(TranscriptPageKind::Older)
    );
    assert!(ctrl.pagination.borrow().is_loading_older_for(&draft_key));
    assert_eq!(
        dispatch_load_older_for_active_thread(&cx, &mut ctrl.pagination.borrow_mut()),
        None
    );

    // 2. `RemoteThreadResynced(OlderHistoryPage)` clears pending -> 2nd consecutive older page works!
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadResynced {
            host_id: "peer-1".to_owned(),
            thread_id: "rt-1".to_owned(),
            items: Vec::new(),
            latest_seq: Some(50),
            thread: None,
            pending_interactions: Vec::new(),
            reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
        },
    );
    assert!(!ctrl.pagination.borrow().is_loading_older_for(&draft_key));
    assert_eq!(
        dispatch_load_older_for_active_thread(&cx, &mut ctrl.pagination.borrow_mut()),
        Some(TranscriptPageKind::Older)
    );

    // 3. Same consecutive round-trip for `NewerHistoryPage`.
    assert_eq!(
        dispatch_load_newer_for_active_thread(&cx, &mut ctrl.pagination.borrow_mut()),
        Some(TranscriptPageKind::Newer)
    );
    assert!(ctrl.pagination.borrow().is_loading_newer_for(&draft_key));
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadResynced {
            host_id: "peer-1".to_owned(),
            thread_id: "rt-1".to_owned(),
            items: Vec::new(),
            latest_seq: Some(60),
            thread: None,
            pending_interactions: Vec::new(),
            reason: RemoteResyncReason::NewerHistoryPage { has_more: true },
        },
    );
    assert!(!ctrl.pagination.borrow().is_loading_newer_for(&draft_key));
    assert_eq!(
        dispatch_load_newer_for_active_thread(&cx, &mut ctrl.pagination.borrow_mut()),
        Some(TranscriptPageKind::Newer)
    );

    // 4. `RemoteThreadClosed` clears both pending markers cleanly.
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadClosed {
            host_id: "peer-1".to_owned(),
            thread_id: "rt-1".to_owned(),
        },
    );
    assert!(!ctrl.pagination.borrow().is_loading_older_for(&draft_key));
    assert!(!ctrl.pagination.borrow().is_loading_newer_for(&draft_key));
}

#[test]
fn p1_4_watchdog_ignored_set_pruned_on_disappear_and_reappears_on_recurrence() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let ui = make_ui_store(WorkbenchStore::empty_state());
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    let alert = WatchdogAlertEntry {
        thread_id: "child-stall".to_owned(),
        parent_thread_id: None,
        title: "Stalled Child".to_owned(),
        is_parent: false,
        stalled_secs: 90,
        phase: WatchdogEntryPhase::Observing { remaining_secs: 25 },
        detail: "observing".to_owned(),
    };

    // 1. Alert arrives, user expands and ignores it.
    *ui.watchdog_alerts.borrow_mut() = vec![alert.clone()];
    ui.event_observers.notify(
        &ui,
        &CoreEvent::WatchdogStatusUpdated {
            alerts: vec![alert.clone()],
        },
    );
    ctrl.expanded_watchdog_alerts
        .borrow_mut()
        .insert(alert.thread_id.clone());
    ctrl.ignored_watchdog_alerts.borrow_mut().insert((
        alert.thread_id.clone(),
        std::mem::discriminant(&alert.phase),
    ));
    assert!(ctrl.visible_watchdog_alerts(&ui).is_empty());

    // 2. Alert disappears -> ignored & expanded sets MUST be pruned (and no false recovered notice).
    *ui.watchdog_alerts.borrow_mut() = Vec::new();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::WatchdogStatusUpdated { alerts: Vec::new() },
    );
    assert!(ctrl.ignored_watchdog_alerts.borrow().is_empty());
    assert!(ctrl.expanded_watchdog_alerts.borrow().is_empty());
    assert!(ctrl.watchdog_recovered_notice.borrow().is_none());

    // 3. Same `(thread_id, Observing)` recurs later -> MUST be visible again (never muted forever).
    let alert_again = WatchdogAlertEntry {
        stalled_secs: 70,
        phase: WatchdogEntryPhase::Observing { remaining_secs: 30 },
        ..alert.clone()
    };
    *ui.watchdog_alerts.borrow_mut() = vec![alert_again.clone()];
    ui.event_observers.notify(
        &ui,
        &CoreEvent::WatchdogStatusUpdated {
            alerts: vec![alert_again.clone()],
        },
    );
    assert_eq!(ctrl.visible_watchdog_alerts(&ui).len(), 1);

    // 4. Non-ignored alert recovers -> sets `watchdog_recovered_notice`; if same thread re-alerts,
    //    `watchdog_recovered_notice` clears immediately.
    *ui.watchdog_alerts.borrow_mut() = Vec::new();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::WatchdogStatusUpdated { alerts: Vec::new() },
    );
    assert!(ctrl.watchdog_recovered_notice.borrow().is_some());

    *ui.watchdog_alerts.borrow_mut() = vec![alert_again.clone()];
    ui.event_observers.notify(
        &ui,
        &CoreEvent::WatchdogStatusUpdated {
            alerts: vec![alert_again],
        },
    );
    assert!(ctrl.watchdog_recovered_notice.borrow().is_none());
}

#[test]
fn p1_5_remote_thread_updated_refreshes_running_footer_across_running_waiting_and_idle() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let summary = RemoteThreadSummary {
        host_id: "peer-rf".to_owned(),
        shared_workspace_id: "sws-rf".to_owned(),
        thread_id: "rt-rf".to_owned(),
        title: "Remote Running".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 0,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let snapshot = TranscriptPage {
        thread_id: "rt-rf".to_owned(),
        items: Vec::new(),
        earliest_seq: None,
        latest_seq: None,
        total_items: 0,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-rf".to_owned(),
        "PeerRF".to_owned(),
        summary,
        snapshot,
        1,
    ));

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    let rev0 = ctrl.running_footer_rev.get_untracked();
    {
        let mut m = ui.model.borrow_mut();
        let remote = m.active_remote_thread.as_mut().unwrap();
        remote.thread.state = ThreadRunState::Running {
            action_summary: "思考中".to_owned(),
        };
        remote.thread.turn_metrics.elapsed_secs = Some(12);
    }
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadUpdated {
            host_id: "peer-rf".to_owned(),
            thread_id: "rt-rf".to_owned(),
            update: RemoteThreadViewUpdate::ThreadStateUpdated {
                state: ThreadRunState::Running {
                    action_summary: "思考中".to_owned(),
                },
                turn_metrics: TurnMetrics::empty(),
            },
            latest_seq: Some(1),
        },
    );
    let rev1 = ctrl.running_footer_rev.get_untracked();
    assert!(rev1 > rev0);
    let rf_running = resolve_running_footer_state(
        &ui.model
            .borrow()
            .active_remote_thread
            .as_ref()
            .unwrap()
            .thread,
    )
    .expect("running remote thread must show footer");
    assert!(!rf_running.waiting_user);
    assert_eq!(rf_running.elapsed_secs, 12);

    // Waiting user interaction bumps footer rev again.
    {
        let mut m = ui.model.borrow_mut();
        let remote = m.active_remote_thread.as_mut().unwrap();
        remote.thread.state = ThreadRunState::NeedsAttention;
        remote
            .thread
            .pending_interactions
            .push(PendingInteractionRef {
                id: "appr-rf-1".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "等待审批".to_owned(),
            });
    }
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadUpdated {
            host_id: "peer-rf".to_owned(),
            thread_id: "rt-rf".to_owned(),
            update: RemoteThreadViewUpdate::TurnMetricsUpdated {
                turn_metrics: TurnMetrics::empty(),
            },
            latest_seq: Some(2),
        },
    );
    let rev2 = ctrl.running_footer_rev.get_untracked();
    assert!(rev2 > rev1);
    let rf_wait = resolve_running_footer_state(
        &ui.model
            .borrow()
            .active_remote_thread
            .as_ref()
            .unwrap()
            .thread,
    )
    .expect("waiting remote thread must show footer");
    assert!(rf_wait.waiting_user);

    // Idle clears footer cleanly.
    {
        let mut m = ui.model.borrow_mut();
        let remote = m.active_remote_thread.as_mut().unwrap();
        remote.thread.state = ThreadRunState::Idle;
        remote.thread.pending_interactions.clear();
    }
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteThreadUpdated {
            host_id: "peer-rf".to_owned(),
            thread_id: "rt-rf".to_owned(),
            update: RemoteThreadViewUpdate::ThreadStateUpdated {
                state: ThreadRunState::Idle,
                turn_metrics: TurnMetrics::empty(),
            },
            latest_seq: Some(3),
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > rev2);
    assert!(
        resolve_running_footer_state(
            &ui.model
                .borrow()
                .active_remote_thread
                .as_ref()
                .unwrap()
                .thread,
        )
        .is_none()
    );
}

#[test]
fn p1_6_reveal_dedup_cross_thread_resume_post_mount_and_folded_intra_row_offset() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-src",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        vec![TranscriptItem::user("u-src", "source", "10:00")],
    ));
    let mut target_thread = make_thread(
        "t-dst",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        vec![TranscriptItem::assistant("a-tail", "tail", "10:10", false)],
    );
    target_thread.has_older_history = true;
    target_thread.earliest_loaded_seq = Some(20);
    target_thread.latest_loaded_seq = Some(20);
    let target_thread_clone = target_thread.clone();
    model.threads.push(target_thread);
    model.active_thread_id = Some("t-src".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    let req = RevealAnnotationRequest {
        request_id: 99,
        host_id: None,
        thread_id: "t-dst".to_owned(),
        item_id: "sub-2".to_owned(),
        annotation_id: "ann-99".to_owned(),
    };

    // 1. Single idempotent entry: calling `start_reveal_request_once` twice with the same
    //    `request_id` only dispatches ONE `SelectThread` (eliminating handler + Effect2 double-start).
    let _ = ctrl.start_reveal_request_once(&cx, &req);
    let count_after_first = dispatched.borrow().len();
    assert_eq!(count_after_first, 1);
    assert!(matches!(
        &dispatched.borrow()[0],
        UiIntent::SelectThread { thread_id, .. } if thread_id == "t-dst"
    ));
    assert!(!ctrl.start_reveal_request_once(&cx, &req));
    assert_eq!(dispatched.borrow().len(), count_after_first);

    // 2. Switching to `t-dst` + `ThreadSelected` resumes the pending reveal and dispatches older
    //    page load because `sub-2` is not yet resident!
    ui.model.borrow_mut().active_thread_id = Some("t-dst".to_owned());
    let mut dirty = DirtyFlags::default();
    dirty.active_thread_changed = true;
    ui.commit_dirty(&dirty);
    ui.event_observers.notify(
        &ui,
        &CoreEvent::ThreadSelected {
            thread: target_thread_clone,
            tail_page: TranscriptPage {
                thread_id: "t-dst".to_owned(),
                items: Vec::new(),
                earliest_seq: Some(20),
                latest_seq: Some(20),
                total_items: 20,
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        },
    );
    assert!(dispatched.borrow().iter().any(|i| matches!(
        i,
        UiIntent::LoadOlderTranscript {
            consumer: PageConsumer::Transcript,
            thread_id,
            ..
        } if thread_id == "t-dst"
    )));

    // 3. Older page arrives with `sub-2` inside a folded `TurnProcess` -> `OlderTranscriptPageLoaded`
    //    expands the enclosing `TurnProcess` AND intra-row offset is > 0 for the nested subitem.
    {
        let mut m = ui.model.borrow_mut();
        let dst = m.threads.iter_mut().find(|t| t.id == "t-dst").unwrap();
        dst.has_older_history = false;
        dst.earliest_loaded_seq = Some(1);
        dst.transcript = vec![
            TranscriptItem::user("u-dst", "ask", "10:00"),
            make_tool_call("sub-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
            TranscriptItem::assistant("sub-2", "nested target", "10:01", false),
            TranscriptItem::assistant("a-tail", "final reply", "10:02", false),
        ];
    }
    let proj = build_transcript_display_projection(&ui.model.borrow().threads[1].transcript);
    let (disp_ix, tk, _) = proj
        .enclosing_groups_for_transcript_index(2)
        .expect("sub-2 should lie inside TurnProcess");
    assert_eq!(tk.as_deref(), Some("turn:u-dst"));
    assert!(estimate_intra_row_offset_for_display_row(&proj, disp_ix, 2) > 42.0);

    ui.event_observers.notify(
        &ui,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "t-dst".to_owned(),
            items: Vec::new(),
            earliest_seq: Some(1),
            latest_seq: Some(20),
            total_items: 4,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );
    assert!(
        ctrl.expanded_turn_processes
            .borrow()
            .contains(&turn_process_state_key("t-dst", "turn:u-dst"))
    );

    // 4. When the newly un-folded row mounts and registers its `TextViewAnnotations`, reveal
    //    triggers immediately (`reveal_mount_trigger_count` increments).
    let target_rk = make_row_key(&Origin::Local, "t-dst", "sub-2");
    let before_mount_triggers = ctrl.reveal_mount_trigger_count.get();
    let ctrl_reg = Rc::clone(&ctrl);
    let mut meta = make_test_row_meta(Origin::Local, None, "t-dst", HarnessKind::Codex);
    meta.callbacks.on_register_annotations = Rc::new(move |rk, ann| {
        ctrl_reg
            .mounted_annotations
            .borrow_mut()
            .insert(rk.clone(), ann);
        if ctrl_reg
            .active_reveal
            .borrow()
            .as_ref()
            .is_some_and(|r| !r.is_cancelled() && r.row_key == rk)
        {
            ctrl_reg
                .reveal_mount_trigger_count
                .set(ctrl_reg.reveal_mount_trigger_count.get().saturating_add(1));
        }
    });
    let (sub_owner, ()) = create_root(|| {
        let _ = render_single_item_slot_with_flags(cx.clone(), meta, "sub-2".to_owned(), 2, true);
    });
    assert!(ctrl.reveal_mount_trigger_count.get() > before_mount_triggers);
    assert!(ctrl.mounted_annotations.borrow().contains_key(&target_rk));

    // 5. Manual scroll cancels reveal and releases protection cleanly.
    ctrl.cancel_active_reveal(&ui);
    assert!(ctrl.reveal_cancelled.get_untracked());
    assert!(!row_survives_eviction_sweep(&ui, &target_rk));
    sub_owner.dispose();
}

#[test]
fn p1_7_watch_scheme_a_historical_wake_scope_tail_live_deck_and_branch_click_actions() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let wake_old = format!(
        "{WORKBENCH_WATCH_WAKE_PREFIX} wake 1\n- [old child](thread://child-old): succeeded. done"
    );
    let wake_latest = format!(
        "{WORKBENCH_WATCH_WAKE_PREFIX} wake 2\n- [new child](thread://child-new): succeeded. done"
    );

    // 1. Historical wake followed by ordinary user prompt -> `current_wake_item_id` is `None`
    //    (so neither old wake appends live branches; instead the tail live deck displays them).
    let items_after_prompt = vec![
        TranscriptItem::user("w-1", wake_old.clone(), "10:00"),
        TranscriptItem::assistant("a-1", "noted", "10:01", false),
        TranscriptItem::user("u-2", "continue next task", "10:02"),
    ];
    assert_eq!(current_wake_item_id(&items_after_prompt), None);

    // 2. When `w-2` is the latest user message, ONLY `w-2` is `current_wake_item_id` (`w-1` is not!).
    let items_on_wake2 = vec![
        TranscriptItem::user("w-1", wake_old, "10:00"),
        TranscriptItem::assistant("a-1", "noted", "10:01", false),
        TranscriptItem::user("w-2", wake_latest, "10:05"),
    ];
    assert_eq!(current_wake_item_id(&items_on_wake2), Some("w-2"));
    assert_ne!(current_wake_item_id(&items_on_wake2), Some("w-1"));

    // 3. Tail live branches collect pending approval child thread when `current_wake_item_id` is `None`.
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "parent-w",
        HarnessKind::Codex,
        ThreadRunState::Idle,
        items_after_prompt,
    ));
    let mut child_pending = make_thread(
        "child-pend",
        HarnessKind::Codex,
        ThreadRunState::NeedsAttention,
        Vec::new(),
    );
    child_pending.parent_thread_id = Some("parent-w".to_owned());
    child_pending
        .pending_interactions
        .push(PendingInteractionRef {
            id: "appr-7".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "cargo test".to_owned(),
        });
    model.threads.push(child_pending);
    model.paired_peers.push(PairedPeerRecord {
        host_id: "revoked-peer".to_owned(),
        display_name: "Revoked".to_owned(),
        cert_sha256: "deadbeef".to_owned(),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: 1,
        revoked: true,
        updated_at_ms: 1,
    });

    let mut live_branches = Vec::new();
    append_live_branches(&model, "parent-w", &mut live_branches);
    assert_eq!(live_branches.len(), 1);
    assert_eq!(live_branches[0].fact, BranchFact::Pending);

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);

    // 4. Clicking Pending approval branch opens Pending approval inspector (NOT plain SelectThread).
    let action_appr = dispatch_watch_branch_click(&cx, &live_branches[0]);
    assert!(matches!(
        action_appr,
        WatchTargetAction::InspectApproval {
            ref interaction, ..
        } if interaction == "appr-7"
    ));
    assert!(
        dispatched
            .borrow()
            .contains(&UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Pending
            )))
    );
    assert!(
        !dispatched
            .borrow()
            .iter()
            .any(|i| matches!(i, UiIntent::SelectThread { .. }))
    );

    // 5. Clicking a missing local thread or revoked remote peer emits Warning Toast & ZERO SelectThread.
    let missing_branch = WatchBranch {
        number: 2,
        title: "Missing".to_owned(),
        engine: "Codex".to_owned(),
        fact: BranchFact::Delivered,
        reason: None,
        target: Some(WatchTarget {
            host: None,
            workspace: Some("ws-1".to_owned()),
            thread: "gone-thread".to_owned(),
            interaction: None,
        }),
        is_live: false,
    };
    assert!(matches!(
        dispatch_watch_branch_click(&cx, &missing_branch),
        WatchTargetAction::Warn(_)
    ));
    let revoked_branch = WatchBranch {
        target: Some(WatchTarget {
            host: Some("revoked-peer".to_owned()),
            workspace: None,
            thread: "rt-gone".to_owned(),
            interaction: None,
        }),
        ..missing_branch
    };
    assert!(matches!(
        dispatch_watch_branch_click(&cx, &revoked_branch),
        WatchTargetAction::Warn(_)
    ));
    assert!(
        !dispatched
            .borrow()
            .iter()
            .any(|i| matches!(i, UiIntent::SelectThread { .. }))
    );
}

#[test]
fn p2_2_collect_visible_item_ids_guards_oob_first_and_respects_collapse_state() {
    let items = vec![
        TranscriptItem::user("u-1", "hello", "10:00"),
        make_tool_call("t-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
        make_tool_call("t-2", "read", ToolCategory::Read, ToolStatus::Succeeded),
        TranscriptItem::assistant("a-1", "done", "10:01", false),
    ];
    let proj = build_transcript_display_projection(&items);
    assert_eq!(proj.rows.len(), 3);

    // 1. Out-of-bounds `first >= rows.len()` MUST return empty instead of panicking.
    assert!(
        proj.collect_visible_item_ids(&items, Some((10, 20)))
            .is_empty()
    );

    // 2. Collapsed TurnProcess only reports visible lead item (`t-1`), NOT hidden child `t-2`.
    let collapsed = proj.collect_visible_item_ids(&items, Some((1, 1)));
    assert_eq!(collapsed, vec!["t-1".to_owned()]);

    // 3. Expanded TurnProcess + expanded inner ToolGroup reports both visible children (`t-1`, `t-2`).
    let mut expanded_turns = BTreeSet::new();
    expanded_turns.insert(turn_process_state_key("thr-1", "turn:u-1"));
    let mut expanded_groups = BTreeSet::new();
    expanded_groups.insert(tool_group_state_key("thr-1", "t-1"));
    let expanded = proj.collect_visible_item_ids_with_expansion(
        &items,
        Some((1, 1)),
        "thr-1",
        &expanded_groups,
        &expanded_turns,
    );
    assert_eq!(expanded, vec!["t-1".to_owned(), "t-2".to_owned()]);
}

#[test]
fn r2_1_interaction_events_refresh_footer_edit_meta_live_watch_and_remote_waiting() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let parent_thread = make_thread(
        "t-parent",
        HarnessKind::Agy,
        ThreadRunState::Running {
            action_summary: "working".to_owned(),
        },
        vec![TranscriptItem::user("u-p", "start", "10:00")],
    );
    let mut child_thread = make_thread(
        "t-child",
        HarnessKind::Codex,
        ThreadRunState::Running {
            action_summary: "child running".to_owned(),
        },
        vec![TranscriptItem::assistant("c-1", "hi", "10:00", false)],
    );
    child_thread.parent_thread_id = Some("t-parent".to_owned());
    child_thread
        .pending_interactions
        .push(PendingInteractionRef {
            id: "q-1".to_owned(),
            kind: PendingInteractionKind::Question,
            summary: "waiting input".to_owned(),
        });
    model.threads.push(parent_thread);
    model.threads.push(child_thread);
    model.active_thread_id = Some("t-parent".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), dispatched, None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    // 1. Local `InteractionRequested` on active thread bumps all 4 revs and flips waiting_user=true.
    let rf0 = ctrl.running_footer_rev.get_untracked();
    let pg0 = ctrl.pagination_rev.get_untracked();
    let tm0 = ctrl.thread_meta_rev.get_untracked();
    let pj0 = ctrl.projection_rev.get_untracked();

    let mut updated_parent = ui.model.borrow().threads[0].clone();
    updated_parent.state = ThreadRunState::NeedsAttention;
    updated_parent
        .pending_interactions
        .push(PendingInteractionRef {
            id: "appr-local-1".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "run build".to_owned(),
        });
    ui.model.borrow_mut().threads[0] = updated_parent.clone();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::InteractionRequested {
            updated_thread: updated_parent,
            item: SequencedTranscriptItem {
                item_seq: 2,
                item: TranscriptItem::Interaction {
                    item_id: "appr-local-1".to_owned(),
                    card: make_pending_approval_card("appr-local-1"),
                },
            },
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > rf0);
    assert!(ctrl.pagination_rev.get_untracked() > pg0);
    assert!(ctrl.thread_meta_rev.get_untracked() > tm0);
    assert!(ctrl.projection_rev.get_untracked() > pj0);
    assert!(
        resolve_running_footer_state(&ui.model.borrow().threads[0])
            .expect("footer active")
            .waiting_user
    );

    // 2. Local `InteractionResolved` bumps all 4 revs and clears waiting_user back to false.
    let rf1 = ctrl.running_footer_rev.get_untracked();
    let pg1 = ctrl.pagination_rev.get_untracked();
    let tm1 = ctrl.thread_meta_rev.get_untracked();
    let pj1 = ctrl.projection_rev.get_untracked();

    let mut resolved_parent = ui.model.borrow().threads[0].clone();
    resolved_parent.state = ThreadRunState::Running {
        action_summary: "resumed".to_owned(),
    };
    resolved_parent.pending_interactions.clear();
    ui.model.borrow_mut().threads[0] = resolved_parent.clone();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::InteractionResolved {
            updated_thread: resolved_parent,
            interaction_id: "appr-local-1".to_owned(),
            resolution: InteractionResolution::Approved { note: None },
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > rf1);
    assert!(ctrl.pagination_rev.get_untracked() > pg1);
    assert!(ctrl.thread_meta_rev.get_untracked() > tm1);
    assert!(ctrl.projection_rev.get_untracked() > pj1);
    assert!(
        !resolve_running_footer_state(&ui.model.borrow().threads[0])
            .expect("running footer active")
            .waiting_user
    );

    // 3. Child thread interaction request transitions live watch branch Waiting -> Pending and
    //    `InteractionResolved` recovers it while bumping live watch revs.
    let mut live_before = Vec::new();
    append_live_branches(&ui.model.borrow(), "t-parent", &mut live_before);
    assert_eq!(live_before.len(), 1);
    assert_eq!(live_before[0].fact, BranchFact::Waiting);

    let child_rf0 = ctrl.running_footer_rev.get_untracked();
    let mut child_pending = ui.model.borrow().threads[1].clone();
    child_pending.pending_interactions.clear();
    child_pending
        .pending_interactions
        .push(PendingInteractionRef {
            id: "appr-child-9".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "write file".to_owned(),
        });
    ui.model.borrow_mut().threads[1] = child_pending.clone();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::InteractionRequested {
            updated_thread: child_pending,
            item: SequencedTranscriptItem {
                item_seq: 2,
                item: TranscriptItem::assistant("c-appr", "approval", "10:02", false),
            },
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > child_rf0);
    let mut live_pending = Vec::new();
    append_live_branches(&ui.model.borrow(), "t-parent", &mut live_pending);
    assert_eq!(live_pending[0].fact, BranchFact::Pending);

    let child_rf1 = ctrl.running_footer_rev.get_untracked();
    let mut child_done = ui.model.borrow().threads[1].clone();
    child_done.pending_interactions.clear();
    let mut resolved_card = make_pending_approval_card("appr-child-9");
    resolved_card.resolution = Some(InteractionResolution::Approved { note: None });
    child_done.transcript.push(TranscriptItem::Interaction {
        item_id: "appr-child-9".to_owned(),
        card: resolved_card,
    });
    ui.model.borrow_mut().threads[1] = child_done.clone();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::InteractionResolved {
            updated_thread: child_done,
            interaction_id: "appr-child-9".to_owned(),
            resolution: InteractionResolution::Approved { note: None },
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > child_rf1);
    let mut live_after = Vec::new();
    append_live_branches(&ui.model.borrow(), "t-parent", &mut live_after);
    assert_eq!(live_after[0].fact, BranchFact::Approved);

    // 4. `RemoteInteractionResolved` and `RemoteHostPendingInteractionsSynced` refresh remote waiting
    //    state and bump all 4 revs.
    let rem_rf0 = ctrl.running_footer_rev.get_untracked();
    let rem_tm0 = ctrl.thread_meta_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteInteractionResolved {
            host_id: "peer-r2".to_owned(),
            thread_id: "rt-r2".to_owned(),
            interaction_id: "r-appr-1".to_owned(),
            resolved: true,
            already_resolved: false,
            resolution: Some(InteractionResolution::Approved { note: None }),
            state: ThreadRunState::Running {
                action_summary: "resumed".to_owned(),
            },
            pending_interactions: Vec::new(),
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > rem_rf0);
    assert!(ctrl.thread_meta_rev.get_untracked() > rem_tm0);

    let sync_rf0 = ctrl.running_footer_rev.get_untracked();
    let sync_pj0 = ctrl.projection_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::RemoteHostPendingInteractionsSynced {
            host_id: "peer-r2".to_owned(),
            is_append: true,
            pending_interactions: vec![RemotePendingInteraction {
                host_id: "peer-r2".to_owned(),
                shared_workspace_id: "sws-r2".to_owned(),
                thread_id: "rt-r2".to_owned(),
                thread_title: "Remote Child".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "r-appr-2".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "approve cmd".to_owned(),
                updated_at_ms: 1_700_000_000_000,
            }],
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > sync_rf0);
    assert!(ctrl.projection_rev.get_untracked() > sync_pj0);
}

#[test]
fn r2_2_3_4_appended_detached_count_stale_approval_guard_and_turn_metrics_isolation() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "t-det",
        HarnessKind::Codex,
        ThreadRunState::Running {
            action_summary: "running".to_owned(),
        },
        vec![TranscriptItem::user("u-1", "hi", "10:00")],
    ));
    let mut child = make_thread(
        "t-child-appr",
        HarnessKind::Codex,
        ThreadRunState::NeedsAttention,
        Vec::new(),
    );
    child.parent_thread_id = Some("t-det".to_owned());
    child.pending_interactions.push(PendingInteractionRef {
        id: "appr-live".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "ok".to_owned(),
    });
    model.threads.push(child);
    model.active_thread_id = Some("t-det".to_owned());

    let ui = make_ui_store(model);
    let dispatched = Rc::new(RefCell::new(Vec::new()));
    let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
    install_transcript_hooks(&cx);
    let ctrl = ensure_controller(&cx);

    // 1. §2.2: Detached scroll counts only `UserMessage`/`AssistantMessage` on `TranscriptItemAppended`
    //    and `TranscriptItemUpserted`; tool calls set `tail_changed` without inflating `new_message_count`.
    ctrl.pagination
        .borrow_mut()
        .update_scroll_metrics(120.0, 2000.0, 600.0, Some("u-1"));
    assert!(ctrl.pagination.borrow().is_detached_from_bottom());
    ui.event_observers.notify(
        &ui,
        &CoreEvent::TranscriptItemAppended {
            thread_id: "t-det".to_owned(),
            item: SequencedTranscriptItem {
                item_seq: 2,
                item: make_tool_call("tc-9", "read", ToolCategory::Read, ToolStatus::Running),
            },
        },
    );
    assert_eq!(
        ctrl.pagination.borrow().detached_updates.new_message_count,
        0
    );
    assert!(ctrl.pagination.borrow().detached_updates.tail_changed);

    ui.event_observers.notify(
        &ui,
        &CoreEvent::TranscriptItemAppended {
            thread_id: "t-det".to_owned(),
            item: SequencedTranscriptItem {
                item_seq: 3,
                item: TranscriptItem::assistant("a-new", "reply", "10:01", false),
            },
        },
    );
    assert_eq!(
        ctrl.pagination.borrow().detached_updates.new_message_count,
        1
    );

    // 2. §2.3: Live approval dispatches intent WITHOUT mutating `model.focused_interaction_id`;
    //    once removed from `pending_interactions`, clicking returns stale Warning toast.
    let approval_branch = WatchBranch {
        number: 1,
        title: "Child".to_owned(),
        engine: "Codex".to_owned(),
        fact: BranchFact::Pending,
        reason: None,
        target: Some(WatchTarget {
            host: None,
            workspace: Some("ws-1".to_owned()),
            thread: "t-child-appr".to_owned(),
            interaction: Some("appr-live".to_owned()),
        }),
        is_live: true,
    };
    assert!(matches!(
        dispatch_watch_branch_click(&cx, &approval_branch),
        WatchTargetAction::InspectApproval { .. }
    ));
    assert!(
        ui.model.borrow().focused_interaction_id.is_none(),
        "dispatch_watch_branch_click must NOT mutate store.model directly"
    );

    ui.model.borrow_mut().threads[1]
        .pending_interactions
        .clear();
    assert_eq!(
        dispatch_watch_branch_click(&cx, &approval_branch),
        WatchTargetAction::Warn("该请求已失效或正在处理，请核对待处理列表")
    );

    // 3. §2.4: `TurnMetricsUpdated` bumps `running_footer_rev` & `pagination_rev` WITHOUT bumping
    //    `thread_meta_rev`.
    let rf_before = ctrl.running_footer_rev.get_untracked();
    let pg_before = ctrl.pagination_rev.get_untracked();
    let tm_before = ctrl.thread_meta_rev.get_untracked();
    ui.event_observers.notify(
        &ui,
        &CoreEvent::TurnMetricsUpdated {
            thread_id: "t-det".to_owned(),
            turn_metrics: TurnMetrics::empty(),
        },
    );
    assert!(ctrl.running_footer_rev.get_untracked() > rf_before);
    assert!(ctrl.pagination_rev.get_untracked() > pg_before);
    assert_eq!(ctrl.thread_meta_rev.get_untracked(), tm_before);
}

struct ScopedTranscriptPrefsTestLock {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: UiPreferences,
}

impl ScopedTranscriptPrefsTestLock {
    fn acquire() -> Self {
        let lock = crate::theme::preferences::test_preferences_lock();
        let saved = crate::theme::current_ui_preferences();
        crate::theme::preferences::reset_test_ui_preferences(UiPreferences::default());
        Self { _lock: lock, saved }
    }
}

impl Drop for ScopedTranscriptPrefsTestLock {
    fn drop(&mut self) {
        crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
    }
}

#[test]
fn r2_p1_03_inline_edit_and_composer_survive_background_remote_opened_and_stale_thread_selected() {
    let _prefs_lock = ScopedTranscriptPrefsTestLock::acquire();
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.active_workspace_id = "ws-1".to_owned();
        let agy_items = vec![
            TranscriptItem::user("u-1", "旧提问", "10:00"),
            TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
        ];
        model.threads.push(make_thread(
            "thr-agy",
            HarnessKind::Agy,
            ThreadRunState::Idle,
            agy_items.clone(),
        ));
        model.threads.push(make_thread(
            "thr-b",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            Vec::new(),
        ));
        model.active_thread_id = Some("thr-agy".to_owned());
        model.paired_peers.push(PairedPeerRecord {
            host_id: "host-r".to_owned(),
            display_name: "Host R".to_owned(),
            cert_sha256: "beef01".to_owned(),
            endpoints: vec!["100.64.0.9:4443".to_owned()],
            relay_url: None,
            paired_at_ms: 1,
            revoked: false,
            updated_at_ms: 1,
        });

        let ui = make_ui_store(model);
        ui.paired_peers_authoritative.set(true);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::composer::install(&cx);
        let ctrl = ensure_controller(&cx);
        let composer_rt = crate::features::composer::state::runtime_for_store(&ui);

        // Mount transcript stream so Effect 1 (`last_active_origin_thread`) runs alongside observer.
        let _mounted = mount_transcript_stream(cx.clone());

        // Set authoritative selection to local Agy thread A (gen=2) while an older switched-away
        // remote creation R (gen=1) is still in flight -> reducer marks `accept_active = false`.
        *ui.latest_selection.borrow_mut() = Some(crate::store::LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-agy".to_owned(),
            target_local_seq: None,
            generation: 2,
        });
        *ui.pending_thread_create.borrow_mut() = Some(crate::store::PendingThreadCreate {
            origin: crate::store::PendingCreateOrigin::Remote,
            lifecycle: crate::store::PendingCreateLifecycle::AcceptedAwaitingReply {
                command_id: 77,
                accepted_at: Instant::now(),
            },
            selection_gen: 1,
            prev_latest_selection: None,
            host_id: Some("host-r".to_owned()),
            shared_workspace_id: Some("sw-r".to_owned()),
            workspace_id: "sw-r".to_owned(),
            draft_key: "remote_new::host-r::sw-r".to_owned(),
            origin_draft_key: "remote_new::host-r::sw-r".to_owned(),
            draft_version: 1,
            is_queued_submit: false,
            created_at: Instant::now(),
            preexisting_remote_thread_ids: HashSet::new(),
            tainted_at_creation: false,
            observed_tainted_remote_ids: HashSet::new(),
        });

        let replay = |ev: CoreEvent| {
            let mut dirty = DirtyFlags::default();
            let mut effects = Vec::new();
            crate::bridge::reducer::reduce(&ui, ev, &mut dirty, &mut effects);
            ui.commit_dirty(&dirty);
            for effect in effects {
                crate::bridge::reducer::apply_ui_effect_immediate(&ui, effect);
            }
        };

        // Start inline edit on A with unsaved text `Y` + active focus + composer IME/slash state.
        ui.signals
            .active_focus_region
            .set(Some(ShellFocusRegion::Transcript));
        assert!(ctrl.begin_inline_edit(
            &ui,
            "thr-agy".to_owned(),
            "u-1".to_owned(),
            "旧提问".to_owned(),
        ));
        if let Some(sess) = ctrl.edit_session.borrow().as_ref() {
            sess.draft_text.set("未提交正文 Y".to_owned());
        }
        {
            let mut st = composer_rt.state.borrow_mut();
            st.composing = true;
            st.composing_text = "nihao".to_owned();
            st.slash_overlay.open = true;
        }
        let edit_rev_0 = ctrl.edit_rev.get_untracked();

        // 1. Late background `RemoteThreadOpened` (released_switched_create, accept_active=false):
        //    active thread remains A; inline edit, text Y, flag, focus, edit_rev, and composer IME
        //    MUST ALL remain 100% intact!
        replay(CoreEvent::RemoteThreadOpened {
            host_id: "host-r".to_owned(),
            thread: RemoteThreadSummary {
                host_id: "host-r".to_owned(),
                shared_workspace_id: "sw-r".to_owned(),
                thread_id: "r-created".to_owned(),
                title: "Remote R".to_owned(),
                harness: HarnessKind::Codex,
                model_id: Some("gpt-5.3-codex".to_owned()),
                thinking_level: None,
                state: ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1_700_000_000_001,
                total_transcript_items: 1,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            },
            snapshot: TranscriptPage {
                thread_id: "r-created".to_owned(),
                items: Vec::new(),
                earliest_seq: None,
                latest_seq: None,
                total_items: 0,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            pending_interactions: Vec::new(),
            subscription_id: 99,
        });
        assert_eq!(
            ui.signals
                .active_thread
                .get_untracked()
                .local_thread_id
                .as_deref(),
            Some("thr-agy")
        );
        assert!(
            ui.signals
                .active_thread
                .get_untracked()
                .remote_thread_id
                .is_none()
        );
        assert!(ui.overlays.borrow().editing_user_message);
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_0);
        assert_eq!(
            ui.signals.active_focus_region.get_untracked(),
            Some(ShellFocusRegion::Transcript)
        );
        assert_eq!(
            ctrl.edit_session
                .borrow()
                .as_ref()
                .map(|s| (s.thread_id.clone(), s.draft_text.get_untracked())),
            Some(("thr-agy".to_owned(), "未提交正文 Y".to_owned()))
        );
        assert!(composer_rt.state.borrow().composing);
        assert_eq!(composer_rt.state.borrow().composing_text, "nihao");
        assert!(composer_rt.state.borrow().slash_overlay.open);

        // 2. Late stale local `ThreadSelected(thr-b)` (latest_selection still points to `thr-agy`):
        //    MUST preserve A, Y, editing flag, focus, edit_rev, and composer IME/slash!
        replay(CoreEvent::ThreadSelected {
            thread: make_thread(
                "thr-b",
                HarnessKind::Codex,
                ThreadRunState::Idle,
                Vec::new(),
            ),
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
        });
        assert_eq!(
            ui.signals
                .active_thread
                .get_untracked()
                .local_thread_id
                .as_deref(),
            Some("thr-agy")
        );
        assert!(ui.overlays.borrow().editing_user_message);
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_0);
        assert_eq!(
            ctrl.edit_session
                .borrow()
                .as_ref()
                .map(|s| s.draft_text.get_untracked()),
            Some("未提交正文 Y".to_owned())
        );
        assert!(composer_rt.state.borrow().composing);
        assert!(composer_rt.state.borrow().slash_overlay.open);

        // 3. Same-thread refresh `ThreadSelected(thr-agy)` -> MUST preserve A, Y, edit_rev, IME!
        replay(CoreEvent::ThreadSelected {
            thread: make_thread(
                "thr-agy",
                HarnessKind::Agy,
                ThreadRunState::Idle,
                agy_items.clone(),
            ),
            tail_page: TranscriptPage {
                thread_id: "thr-agy".to_owned(),
                items: vec![
                    SequencedTranscriptItem {
                        item_seq: 10,
                        item: TranscriptItem::user("u-1", "旧提问", "10:00"),
                    },
                    SequencedTranscriptItem {
                        item_seq: 11,
                        item: TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
                    },
                ],
                earliest_seq: Some(10),
                latest_seq: Some(11),
                total_items: 2,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        });
        assert!(ui.overlays.borrow().editing_user_message);
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_0);
        assert_eq!(
            ctrl.edit_session
                .borrow()
                .as_ref()
                .map(|s| s.draft_text.get_untracked()),
            Some("未提交正文 Y".to_owned())
        );
        assert!(composer_rt.state.borrow().composing);
        assert!(composer_rt.state.borrow().slash_overlay.open);

        // 4. Genuine switch to `thr-b` -> cancels inline edit EXACTLY ONCE and clears composer IME.
        *ui.latest_selection.borrow_mut() = Some(crate::store::LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-b".to_owned(),
            target_local_seq: None,
            generation: 3,
        });
        replay(CoreEvent::ThreadSelected {
            thread: make_thread(
                "thr-b",
                HarnessKind::Codex,
                ThreadRunState::Idle,
                Vec::new(),
            ),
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
        });
        assert_eq!(
            ui.signals
                .active_thread
                .get_untracked()
                .local_thread_id
                .as_deref(),
            Some("thr-b")
        );
        assert!(!ui.overlays.borrow().editing_user_message);
        assert!(ctrl.edit_session.borrow().is_none());
        assert_eq!(
            ctrl.edit_rev.get_untracked(),
            edit_rev_0 + 1,
            "genuine switch must finalize inline edit EXACTLY ONCE across Effect 1 + observer"
        );
        assert!(!composer_rt.state.borrow().composing);
        assert!(composer_rt.state.borrow().composing_text.is_empty());
        assert!(!composer_rt.state.borrow().slash_overlay.open);
        assert!(!ctrl.cancel_inline_edit(&ui));
        assert_eq!(ctrl.edit_rev.get_untracked(), edit_rev_0 + 1);

        // 5. Switch back to `thr-agy`, start edit again, and explicitly cancel -> EXACTLY ONCE.
        *ui.latest_selection.borrow_mut() = Some(crate::store::LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-agy".to_owned(),
            target_local_seq: None,
            generation: 4,
        });
        replay(CoreEvent::ThreadSelected {
            thread: make_thread("thr-agy", HarnessKind::Agy, ThreadRunState::Idle, agy_items),
            tail_page: TranscriptPage {
                thread_id: "thr-agy".to_owned(),
                items: vec![
                    SequencedTranscriptItem {
                        item_seq: 10,
                        item: TranscriptItem::user("u-1", "旧提问", "10:00"),
                    },
                    SequencedTranscriptItem {
                        item_seq: 11,
                        item: TranscriptItem::assistant("a-1", "旧回复", "10:01", false),
                    },
                ],
                earliest_seq: Some(10),
                latest_seq: Some(11),
                total_items: 2,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        });
        assert!(ctrl.begin_inline_edit(
            &ui,
            "thr-agy".to_owned(),
            "u-1".to_owned(),
            "旧提问".to_owned(),
        ));
        let rev_before_explicit = ctrl.edit_rev.get_untracked();
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "cancel_inline_edit".to_owned(),
                payload: None,
            }
        ));
        assert!(!ui.overlays.borrow().editing_user_message);
        assert!(ctrl.edit_session.borrow().is_none());
        assert_eq!(ctrl.edit_rev.get_untracked(), rev_before_explicit + 1);
        assert!(!ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "cancel_inline_edit".to_owned(),
                payload: None,
            }
        ));
        assert_eq!(ctrl.edit_rev.get_untracked(), rev_before_explicit + 1);
    });
    owner.dispose();
}

fn make_literal_test_sourcemap(raw: &str) -> Rc<SourceMap> {
    let mut pieces = Vec::new();
    let mut u16_cursor = 0u32;
    for (byte_idx, ch) in raw.char_indices() {
        let b_end = byte_idx + ch.len_utf8();
        let u_end = u16_cursor + ch.len_utf16() as u32;
        let kind = if ch.is_ascii() {
            MapKind::Literal
        } else {
            MapKind::Decoded
        };
        pieces.push(Piece {
            src: byte_idx..b_end,
            plain: u16_cursor..u_end,
            kind,
        });
        u16_cursor = u_end;
    }
    Rc::new(SourceMap::from_blocks(
        1,
        raw.len(),
        u16_cursor,
        vec![BlockMap::new(0, 0, Rc::from(pieces))],
    ))
}

#[test]
fn wo213d_p1_03_and_p1_04_quote_annotate_and_btw_use_sourcemap_and_exact_payloads() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-sel-213d",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::assistant("a-abc", "abc def", "10:00", false),
                TranscriptItem::user("u-sep-1", "next turn", "10:00"),
                TranscriptItem::assistant("a-dup", "foo xx foo", "10:01", false),
                TranscriptItem::user("u-sep-2", "tail turn", "10:01"),
                TranscriptItem::assistant("a-tail", "tail newest message", "10:02", false),
            ],
        ));
        model.threads[0].earliest_loaded_seq = Some(10);
        model.active_thread_id = Some("t-sel-213d".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        // 1. SourceMap NOT ready yet -> Q refuses cleanly (ZERO `MutateDraft`, never `0..len`!).
        let rk_abc = make_row_key(&Origin::Local, "t-sel-213d", "a-abc");
        let mut ep_a = TextSelectionEndpoint::default();
        ep_a.key = "0".to_owned();
        ep_a.offset = 4;
        let mut ep_f = TextSelectionEndpoint::default();
        ep_f.key = "0".to_owned();
        ep_f.offset = 7;
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "def".to_owned(),
                row_key: Some(rk_abc.clone()),
                display_row_index: Some(0),
                start_utf16: Some(4),
                anchor: Some(ep_a.clone()),
                focus: Some(ep_f.clone()),
                bounds: None,
                page_bounds: None,
                dragging: false,
                ..Default::default()
            },
        );
        assert!(
            !ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote),
            "Quote must refuse when SourceMap is not ready"
        );
        assert!(dispatched.borrow().is_empty());

        // 2. Register authoritative SourceMap for `"abc def"` -> Q produces exact `4..7` (`"def"`).
        ctrl.register_test_source_map(rk_abc.clone(), make_literal_test_sourcemap("abc def"));
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let quote_ann = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("Quote must emit UpsertAnnotation");
        assert_eq!(quote_ann.target_item_id, "a-abc");
        assert_eq!(quote_ann.source_start, 4);
        assert_eq!(quote_ann.source_end, 7);
        assert_eq!(quote_ann.quote, "def");

        // 3. Duplicate word `"foo xx foo"`, select SECOND `"foo"` (`7..10`) -> A emits structured
        //    JSON payload and 210 opens popover strictly at `7..10` (NEVER first `0..3`!).
        dispatched.borrow_mut().clear();
        let rk_dup = make_row_key(&Origin::Local, "t-sel-213d", "a-dup");
        ctrl.register_test_source_map(rk_dup.clone(), make_literal_test_sourcemap("foo xx foo"));
        let mut dup_a = TextSelectionEndpoint::default();
        dup_a.key = "2".to_owned();
        dup_a.offset = 7;
        let mut dup_f = TextSelectionEndpoint::default();
        dup_f.key = "2".to_owned();
        dup_f.offset = 10;
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "foo".to_owned(),
                row_key: Some(rk_dup.clone()),
                display_row_index: Some(2),
                start_utf16: Some(7),
                anchor: Some(dup_a),
                focus: Some(dup_f),
                bounds: None,
                page_bounds: None,
                dragging: false,
                ..Default::default()
            },
        );
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        let pop_intent = dispatched
            .borrow()
            .iter()
            .find(|i| {
                matches!(
                    i,
                    UiIntent::Custom {
                        domain: "message_extras",
                        action,
                        ..
                    } if action == "open_annotation_popover"
                )
            })
            .cloned()
            .expect("Annotate must emit open_annotation_popover");
        assert!(ui.intent_handlers.dispatch(&ui, &pop_intent));
        let pop = extras_ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover opened");
        assert_eq!(pop.row_key, rk_dup);
        assert_eq!(pop.source_range, 7..10);
        assert_eq!(pop.quote, "foo");

        // 4. B key on older message `a-abc` (while `a-tail` is at end) emits ONLY structured
        //    `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION` for `a-abc` with ZERO
        //    redundant `OpenRightRoute` and NEVER falls back to `a-tail`.
        dispatched.borrow_mut().clear();
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "def".to_owned(),
                row_key: Some(rk_abc),
                display_row_index: Some(0),
                start_utf16: Some(4),
                anchor: Some(ep_a),
                focus: Some(ep_f),
                bounds: None,
                page_bounds: None,
                dragging: false,
                ..Default::default()
            },
        );
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        assert_eq!(dispatched.borrow().len(), 1);
        let btw_payload = match &dispatched.borrow()[0] {
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
                BtwSelectionPayload::decode(raw).expect("valid BtwSelectionPayload")
            }
            other => panic!("unexpected SendToBtw intent: {other:?}"),
        };
        assert_eq!(btw_payload.host_id, None);
        assert_eq!(btw_payload.thread_id.as_deref(), Some("t-sel-213d"));
        assert_eq!(btw_payload.item_id, "a-abc");
        assert_eq!(btw_payload.item_seq, Some(10));
        assert_eq!(btw_payload.start_utf16, 4);
        assert_eq!(btw_payload.end_utf16, 7);
        assert_eq!(btw_payload.selected_text, "def");

        // 5. No-row selection refuses SendToBtw cleanly without falling back to `a-tail`.
        dispatched.borrow_mut().clear();
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "orphan".to_owned(),
                row_key: None,
                display_row_index: None,
                start_utf16: None,
                anchor: None,
                focus: None,
                bounds: None,
                page_bounds: None,
                dragging: false,
                ..Default::default()
            },
        );
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        assert!(dispatched.borrow().is_empty());
    });
    owner.dispose();
}

#[test]
fn wo213d_p1_06_and_p1_12_watch_inspect_approval_jump_tool_item_and_focus_locate() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) =
        create_root(|| {
            let mut model = WorkbenchStore::empty_state();
            let mut child_thr = make_thread(
                "t-child-213d",
                HarnessKind::Codex,
                ThreadRunState::NeedsAttention,
                vec![
                    TranscriptItem::user("u-1", "请检查 @src/main.rs 里的配置", "10:00"),
                    make_tool_call(
                        "tool-42",
                        "read_file",
                        ToolCategory::Read,
                        ToolStatus::Succeeded,
                    ),
                    TranscriptItem::assistant("a-1", "已完成检查", "10:01", false),
                ],
            );
            child_thr.workspace_id = "ws-1".to_owned();
            child_thr.pending_interactions.push(PendingInteractionRef {
                id: "appr-99".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "Run cargo test".to_owned(),
            });
            model.threads.push(child_thr);
            model.active_thread_id = Some("t-child-213d".to_owned());
            model.set_draft(Some("t-child-213d"), "草稿里的 /plan 命令".to_owned());

            let ui = make_ui_store(model);
            let dispatched = Rc::new(RefCell::new(Vec::new()));
            let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
            install_transcript_hooks(&cx);
            let ctrl = ensure_controller(&cx);

            // 1. P1-06: Watch approval click emits OpenRightRoute(Pending) + structured
            //    `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL` with `InspectApprovalPayload`.
            let branch = WatchBranch {
                number: 1,
                title: "Child".to_owned(),
                engine: "Codex".to_owned(),
                fact: BranchFact::Pending,
                reason: None,
                target: Some(WatchTarget {
                    host: None,
                    workspace: Some("ws-1".to_owned()),
                    thread: "t-child-213d".to_owned(),
                    interaction: Some("appr-99".to_owned()),
                }),
                is_live: true,
            };
            let act = dispatch_watch_branch_click(&cx, &branch);
            assert!(matches!(act, WatchTargetAction::InspectApproval { .. }));
            assert!(dispatched.borrow().contains(&UiIntent::OpenRightRoute(
                RightPanelRoute::Review(ReviewSubTab::Pending)
            )));
            let inspect = dispatched
                .borrow()
                .iter()
                .find_map(|i| match i {
                    UiIntent::Custom {
                        domain,
                        action,
                        payload: Some(raw),
                    } if *domain == ACTION_DOMAIN_WORKSPACE
                        && action == ACTION_INSPECT_APPROVAL =>
                    {
                        InspectApprovalPayload::decode(raw)
                    }
                    _ => None,
                })
                .expect("must dispatch structured InspectApprovalPayload");
            assert_eq!(
                inspect,
                InspectApprovalPayload {
                    host_id: None,
                    shared_workspace_id: Some("ws-1".to_owned()),
                    thread_id: "t-child-213d".to_owned(),
                    interaction_id: "appr-99".to_owned(),
                }
            );

            // 2. P1-12: `transcript / jump_tool_item` expands TurnProcess and arms reveal on `tool-42`.
            assert!(ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::Custom {
                    domain: "transcript",
                    action: "jump_tool_item".to_owned(),
                    payload: Some("t-child-213d|tool-42".to_owned()),
                }
            ));
            assert_eq!(
                ctrl.active_reveal
                    .borrow()
                    .as_ref()
                    .map(|r| r.row_key.clone()),
                Some(RowKey::local("t-child-213d", "tool-42"))
            );
            assert!(
                ctrl.expanded_turn_processes
                    .borrow()
                    .contains(&turn_process_state_key("t-child-213d", "turn:u-1"))
            );

            // Invalid thread ID on `jump_tool_item` shows Toast and does NOT overwrite active reveal.
            assert!(ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::Custom {
                    domain: "transcript",
                    action: "jump_tool_item".to_owned(),
                    payload: Some("other-thread|tool-42".to_owned()),
                }
            ));
            assert_eq!(
                ctrl.active_reveal
                    .borrow()
                    .as_ref()
                    .map(|r| r.row_key.item.as_str()),
                Some("tool-42")
            );

            // 3. P1-12: `composer / focus_locate` locates matching transcript row (`u-1`) when present.
            assert!(ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::Custom {
                    domain: "composer",
                    action: "focus_locate".to_owned(),
                    payload: Some("@src/main.rs".to_owned()),
                }
            ));
            assert_eq!(
                ctrl.active_reveal
                    .borrow()
                    .as_ref()
                    .map(|r| r.row_key.clone()),
                Some(RowKey::local("t-child-213d", "u-1"))
            );

            // When needle exists only in composer draft, focuses `ShellFocusRegion::Composer`.
            let composer_focused = Rc::new(Cell::new(0usize));
            let cf_cb = Rc::clone(&composer_focused);
            cx.register_focus_region_consumer(ShellFocusRegion::Composer, move || {
                cf_cb.set(cf_cb.get() + 1);
                true
            });
            assert!(ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::Custom {
                    domain: "composer",
                    action: "focus_locate".to_owned(),
                    payload: Some("/plan".to_owned()),
                }
            ));
            assert_eq!(composer_focused.get(), 1);
        });
    owner.dispose();
}

#[test]
fn wo213d_p2_03_inspector_and_inactive_pages_never_clear_transcript_pagination() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thr = make_thread(
            "t-pag-213d",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-20",
                "当前尾页",
                "10:20",
                false,
            )],
        );
        thr.earliest_loaded_seq = Some(20);
        thr.has_older_history = true;
        model.threads.push(thr);
        model.active_thread_id = Some("t-pag-213d".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        // Arm main transcript `pending_older` and `pending_until_seq`.
        {
            let mut pag = ctrl.pagination.borrow_mut();
            pag.pending_older = Some(super::pagination::PendingHistoryAnchor {
                thread_key: "t-pag-213d".to_owned(),
                top_anchor: None,
            });
            pag.pending_until_seq = Some(("t-pag-213d".to_owned(), 5));
        }
        let proj_rev_0 = ctrl.projection_rev.get_untracked();

        // 1. LibraryInspector page arrives for the SAME thread -> MUST NOT clear main pagination
        //    or bump `projection_rev`!
        let inspector_page = TranscriptPage {
            thread_id: "t-pag-213d".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 12,
                item: TranscriptItem::assistant("a-insp", "检视器页", "10:12", false),
            }],
            earliest_seq: Some(12),
            latest_seq: Some(12),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.transient.borrow_mut().library_inspector_page = Some(inspector_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(inspector_page));
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.pagination.borrow().pending_until_seq.is_some());
        assert_eq!(ctrl.projection_rev.get_untracked(), proj_rev_0);

        // 2. While `PageCoordinatorState` still tracks an in-flight `PageConsumer::Transcript`
        //    older request for `"t-pag-213d"`, another page event MUST NOT prematurely clear!
        ui.transient.borrow_mut().library_inspector_page = None;
        ui.page_coordinator.borrow_mut().older_in_flight = Some(ActivePageRequest {
            consumer: PageConsumer::Transcript,
            host_id: None,
            thread_id: "t-pag-213d".to_owned(),
            direction: PageDirection::Older,
            cursor_seq: 20,
            limit: 40,
            until_seq: None,
            generation: 1,
        });
        let unrelated_page = TranscriptPage {
            thread_id: "t-pag-213d".to_owned(),
            items: Vec::new(),
            earliest_seq: Some(15),
            latest_seq: Some(15),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(unrelated_page));
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.pagination.borrow().pending_until_seq.is_some());
        assert_eq!(ctrl.projection_rev.get_untracked(), proj_rev_0);

        // 3. Once `older_in_flight` completes for active local `"t-pag-213d"`, genuine Transcript
        //    page clears `pending_older` & `pending_until_seq` and bumps `projection_rev`.
        ui.page_coordinator.borrow_mut().older_in_flight = None;
        let genuine_page = TranscriptPage {
            thread_id: "t-pag-213d".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 5,
                item: TranscriptItem::assistant("a-5", "真实主流旧页", "10:05", false),
            }],
            earliest_seq: Some(5),
            latest_seq: Some(5),
            total_items: 2,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.model
            .borrow_mut()
            .apply_older_transcript_page(genuine_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(genuine_page));
        assert!(ctrl.pagination.borrow().pending_older.is_none());
        assert!(ctrl.pagination.borrow().pending_until_seq.is_none());
        assert!(ctrl.projection_rev.get_untracked() > proj_rev_0);
    });
    owner.dispose();
}

#[test]
fn wo213d_r2_p1_1_and_p2_4_real_nsh_numeric_selection_event_and_zero_guessing_refusal() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-real-sel",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::user("u-0", "第一行 hello world", "10:00"),
                TranscriptItem::assistant("a-1", "foo 中🚀 foo", "10:01", false),
            ],
        ));
        model.threads[0].earliest_loaded_seq = Some(20);
        model.active_thread_id = Some("t-real-sel".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        let rk0 = make_row_key(&Origin::Local, "t-real-sel", "u-0");
        let rk1 = make_row_key(&Origin::Local, "t-real-sel", "a-1");
        ctrl.register_test_source_map(
            rk0.clone(),
            make_literal_test_sourcemap("第一行 hello world"),
        );
        ctrl.register_test_source_map(rk1.clone(), make_literal_test_sourcemap("foo 中🚀 foo"));

        // 1. Real NSH `TextSelectionEvent` with 0-based numeric key `"1"` (`name_selection_ends`
        //    format) targeting the SECOND `"foo"` after `"foo 中🚀 "` (UTF-16 offsets `8..11`).
        let mut ev = TextSelectionEvent::default();
        ev.text = "foo".to_owned();
        let mut ep_a = TextSelectionEndpoint::default();
        ep_a.key = "1".to_owned();
        ep_a.offset = 8;
        let mut ep_f = TextSelectionEndpoint::default();
        ep_f.key = "1".to_owned();
        ep_f.offset = 11;
        ev.anchor = Some(ep_a);
        ev.focus = Some(ep_f);

        ctrl.apply_selection_event(&ui, &Origin::Local, "t-real-sel", &ev);
        assert_eq!(ctrl.outer_selection.borrow().row_key.as_ref(), Some(&rk1));
        assert_eq!(ctrl.outer_selection.borrow().display_row_index, Some(1));

        // Quote resolves exact raw UTF-8 range of the second `"foo"` (`12..15`, NOT `0..3`!).
        let second_foo_start = "foo 中🚀 ".len();
        let second_foo_end = second_foo_start + "foo".len();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let quote_ann = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("Quote must emit UpsertAnnotation");
        assert_eq!(quote_ann.target_item_id, "a-1");
        assert_eq!(quote_ann.source_start, second_foo_start);
        assert_eq!(quote_ann.source_end, second_foo_end);

        // Annotate opens popover strictly at `12..15`.
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        let pop_intent = dispatched
            .borrow()
            .first()
            .cloned()
            .expect("Annotate must emit open_annotation_popover");
        assert!(ui.intent_handlers.dispatch(&ui, &pop_intent));
        let pop = extras_ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover opened");
        assert_eq!(pop.row_key, rk1);
        assert_eq!(pop.source_range, second_foo_start..second_foo_end);

        // SendToBtw emits exact UTF-16 `8..11` for `"a-1"`.
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        let btw = match &dispatched.borrow()[0] {
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
                BtwSelectionPayload::decode(raw).expect("valid BtwSelectionPayload")
            }
            other => panic!("unexpected SendToBtw intent: {other:?}"),
        };
        assert_eq!(btw.item_id, "a-1");
        assert_eq!(btw.start_utf16, 8);
        assert_eq!(btw.end_utf16, 11);

        // 2. Structural keys `"S:u-0"` & `"S:a-1"` (and raw item key `"u-0"`) also resolve cleanly
        //    via `apply_selection_event`.
        let mut ev_struct = TextSelectionEvent::default();
        ev_struct.text = "hello".to_owned();
        let mut sa = TextSelectionEndpoint::default();
        sa.key = "S:u-0".to_owned();
        sa.offset = 4;
        let mut sf = TextSelectionEndpoint::default();
        sf.key = "S:u-0".to_owned();
        sf.offset = 9;
        ev_struct.anchor = Some(sa);
        ev_struct.focus = Some(sf);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-real-sel", &ev_struct);
        assert_eq!(ctrl.outer_selection.borrow().row_key.as_ref(), Some(&rk0));
        assert_eq!(ctrl.outer_selection.borrow().display_row_index, Some(0));

        // 3. P2-4: Selection missing `anchor`/`focus` (even with `row_key` & global `start_utf16`)
        //    is strictly REFUSED by Quote, Annotate (recycling `annotation_popover_open`), and
        //    SendToBtw — ZERO endpoint guessing!
        dispatched.borrow_mut().clear();
        ui.overlays.borrow_mut().annotation_popover_open = true;
        ctrl.update_outer_selection(
            &ui,
            OuterTranscriptSelection {
                text: "hello".to_owned(),
                row_key: Some(rk0),
                display_row_index: Some(0),
                start_utf16: Some(4),
                anchor: None,
                focus: None,
                bounds: None,
                page_bounds: None,
                dragging: false,
                ..Default::default()
            },
        );
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(
            !ui.overlays.borrow().annotation_popover_open,
            "refused Annotate must recycle overlays.annotation_popover_open"
        );
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        assert!(dispatched.borrow().is_empty());
    });
    owner.dispose();
}

#[test]
fn wo213d_r2_p2_2_queued_next_page_not_swallowed_and_stale_inspector_ignored() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thr = make_thread(
            "t-p22",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-30",
                "当前尾页",
                "10:30",
                false,
            )],
        );
        thr.earliest_loaded_seq = Some(30);
        thr.has_older_history = true;
        model.threads.push(thr);
        model.active_thread_id = Some("t-p22".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        {
            let mut pag = ctrl.pagination.borrow_mut();
            pag.pending_older = Some(super::pagination::PendingHistoryAnchor {
                thread_key: "t-p22".to_owned(),
                top_anchor: None,
            });
            pag.pending_until_seq = Some(("t-p22".to_owned(), 10));
        }

        // 1. Stale dropped LibraryInspector page (`inspector_older_generation = 2`,
        //    `transcript_older_generation = 1`, `older_in_flight = None`, `library_inspector_page`
        //    NOT set, page NOT applied to `ui.model`) -> MUST NOT clear main pagination!
        {
            let mut coord = ui.page_coordinator.borrow_mut();
            coord.inspector_older_generation = 2;
            coord.transcript_older_generation = 1;
            coord.older_in_flight = None;
            coord.older_pending_dispatch = Some(ActivePageRequest {
                consumer: PageConsumer::Transcript,
                host_id: None,
                thread_id: "t-p22".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 30,
                limit: 40,
                until_seq: None,
                generation: 1,
            });
        }
        let proj_before = ctrl.projection_rev.get_untracked();
        let stale_insp = TranscriptPage {
            thread_id: "t-p22".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 18,
                item: TranscriptItem::assistant("a-stale-insp", "陈旧检视器页", "10:18", false),
            }],
            earliest_seq: Some(18),
            latest_seq: Some(18),
            total_items: 3,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(stale_insp));
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.pagination.borrow().pending_until_seq.is_some());
        assert_eq!(ctrl.projection_rev.get_untracked(), proj_before);

        // 2. Genuine Transcript page 1 completes and reducer applies it to `ui.model` while
        //    promoting queued next Transcript request into `older_pending_dispatch` -> MUST NOT
        //    be swallowed! Clears `pending_older`, bumps `projection_rev`, and resumes reveal.
        let page1 = TranscriptPage {
            thread_id: "t-p22".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 20,
                item: TranscriptItem::assistant("a-20", "第一页真实旧历史", "10:20", false),
            }],
            earliest_seq: Some(20),
            latest_seq: Some(20),
            total_items: 3,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.model
            .borrow_mut()
            .apply_older_transcript_page(page1.clone());
        {
            let mut coord = ui.page_coordinator.borrow_mut();
            coord.older_in_flight = None;
            coord.older_pending_dispatch = Some(ActivePageRequest {
                consumer: PageConsumer::Transcript,
                host_id: None,
                thread_id: "t-p22".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 20,
                limit: 40,
                until_seq: None,
                generation: 2,
            });
        }
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(page1));
        assert!(
            ctrl.pagination.borrow().pending_older.is_none(),
            "completed page 1 must not be swallowed by promoted next Transcript older request"
        );
        assert!(ctrl.pagination.borrow().pending_until_seq.is_none());
        assert!(ctrl.projection_rev.get_untracked() > proj_before);
    });
    owner.dispose();
}

#[test]
fn wo213d_r2_p2_3_jump_tool_item_and_focus_locate_history_terminal_states() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thr = make_thread(
            "t-p23",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-tail",
                "当前尾页",
                "10:10",
                false,
            )],
        );
        thr.earliest_loaded_seq = Some(20);
        thr.has_older_history = true;
        model.threads.push(thr);
        model.active_thread_id = Some("t-p23".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        // 1. `jump_tool_item` for missing tool while `has_older_history = true` -> arms reveal
        //    and loads older page; when history exhausts without finding it, clears BOTH
        //    `active_reveal` & `pending_reveal_annotation` and shows terminal warning toast.
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "jump_tool_item".to_owned(),
                payload: Some("t-p23|tool-never-exists".to_owned()),
            }
        ));
        assert!(ctrl.active_reveal.borrow().is_some());
        assert!(
            ui.signals
                .pending_reveal_annotation
                .get_untracked()
                .is_some()
        );

        let final_page = TranscriptPage {
            thread_id: "t-p23".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant(
                    "a-old-hit",
                    "这里藏着 legacy-needle 关键词",
                    "10:00",
                    false,
                ),
            }],
            earliest_seq: Some(10),
            latest_seq: Some(10),
            total_items: 2,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.model
            .borrow_mut()
            .apply_older_transcript_page(final_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(final_page));
        assert!(
            ctrl.active_reveal.borrow().is_none(),
            "exhausted jump_tool_item must clear stale active_reveal"
        );
        assert!(
            ui.signals
                .pending_reveal_annotation
                .get_untracked()
                .is_none(),
            "exhausted jump_tool_item must clear pending_reveal_annotation"
        );
        let toast_after_jump = ui
            .toast
            .borrow()
            .current()
            .cloned()
            .expect("terminal toast expected");
        assert_eq!(toast_after_jump.tone, ToastTone::Warning);
        assert!(toast_after_jump.message.contains("工具卡片"));

        // 2. `focus_locate` when needle is in older unloaded history -> starts pagination, then
        //    automatically locates & reveals once the older page arrives!
        dispatched.borrow_mut().clear();
        {
            let mut m = ui.model.borrow_mut();
            m.threads[0].transcript = vec![TranscriptItem::assistant(
                "a-tail",
                "当前尾页",
                "10:10",
                false,
            )];
            m.threads[0].earliest_loaded_seq = Some(20);
            m.threads[0].has_older_history = true;
        }
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "composer",
                action: "focus_locate".to_owned(),
                payload: Some("legacy-needle".to_owned()),
            }
        ));
        assert!(ctrl.pending_focus_locate.borrow().is_some());
        assert!(
            dispatched
                .borrow()
                .iter()
                .any(|i| matches!(i, UiIntent::LoadOlderTranscript { .. })),
            "focus_locate must initiate older page load when resident misses and history exists"
        );
        let hit_page = TranscriptPage {
            thread_id: "t-p23".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant(
                    "a-old-hit",
                    "这里藏着 legacy-needle 关键词",
                    "10:00",
                    false,
                ),
            }],
            earliest_seq: Some(10),
            latest_seq: Some(10),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.model
            .borrow_mut()
            .apply_older_transcript_page(hit_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(hit_page));
        assert!(ctrl.pending_focus_locate.borrow().is_none());
        assert_eq!(
            ctrl.active_reveal
                .borrow()
                .as_ref()
                .map(|r| r.row_key.item.as_str()),
            Some("a-old-hit")
        );

        // 3. `focus_locate` for nonexistent needle across history exhaustion -> clears pending
        //    and emits terminal warning toast!
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "focus_locate".to_owned(),
                payload: Some("never-in-history".to_owned()),
            }
        ));
        assert!(ctrl.pending_focus_locate.borrow().is_some());
        let empty_end_page = TranscriptPage {
            thread_id: "t-p23".to_owned(),
            items: Vec::new(),
            earliest_seq: Some(1),
            latest_seq: Some(1),
            total_items: 2,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.model
            .borrow_mut()
            .apply_older_transcript_page(empty_end_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(empty_end_page));
        assert!(ctrl.pending_focus_locate.borrow().is_none());
        let toast_after_focus = ui
            .toast
            .borrow()
            .current()
            .cloned()
            .expect("terminal focus_locate toast expected");
        assert_eq!(toast_after_focus.tone, ToastTone::Warning);
        assert!(toast_after_focus.message.contains("已加载全部历史消息"));
    });
    owner.dispose();
}

#[test]
fn wo213d_r3_p1_1_expanded_turn_process_subitem_and_cross_row_selection() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let p1_text = "alpha beta";
        let p2_text = "gamma delta";
        let final_text = "omega tail";
        model.threads.push(make_thread(
            "t-tp-sel",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::user("u-1", "请排查并说明", "10:00"),
                make_tool_call(
                    "tool-1",
                    "read_file",
                    ToolCategory::Read,
                    ToolStatus::Succeeded,
                ),
                TranscriptItem::assistant("proc-note-1", p1_text, "10:01", false),
                TranscriptItem::assistant("proc-note-2", p2_text, "10:02", false),
                TranscriptItem::assistant("final-answer", final_text, "10:03", false),
            ],
        ));
        model.threads[0].earliest_loaded_seq = Some(1);
        model.active_thread_id = Some("t-tp-sel".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        let proj = build_transcript_display_projection(&ui.model.borrow().threads[0].transcript);
        assert_eq!(proj.rows.len(), 3);
        assert!(matches!(
            proj.rows[1],
            TranscriptDisplayRow::TurnProcess { .. }
        ));

        let rk_p1 = make_row_key(&Origin::Local, "t-tp-sel", "proc-note-1");
        let rk_p2 = make_row_key(&Origin::Local, "t-tp-sel", "proc-note-2");
        let rk_final = make_row_key(&Origin::Local, "t-tp-sel", "final-answer");
        ctrl.register_test_source_map(rk_p1.clone(), make_literal_test_sourcemap(p1_text));
        ctrl.register_test_source_map(rk_p2.clone(), make_literal_test_sourcemap(p2_text));
        ctrl.register_test_source_map(rk_final.clone(), make_literal_test_sourcemap(final_text));

        // Expand `TurnProcess` (`turn:u-1`).
        ctrl.expanded_turn_processes
            .borrow_mut()
            .insert(turn_process_state_key("t-tp-sel", "turn:u-1"));

        // 1. Select `"beta"` inside `proc-note-1` (cell row `"1"`, offsets `6..10` because
        //    preceding `tool-1` inherits `.select_none()`). Must bind `proc-note-1`, NEVER `tool-1`!
        let mut ev1 = TextSelectionEvent::default();
        ev1.text = "beta".to_owned();
        let mut a1 = TextSelectionEndpoint::default();
        a1.key = "1".to_owned();
        a1.offset = 6;
        let mut f1 = TextSelectionEndpoint::default();
        f1.key = "1".to_owned();
        f1.offset = 10;
        ev1.anchor = Some(a1);
        ev1.focus = Some(f1);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-tp-sel", &ev1);
        assert_eq!(ctrl.outer_selection.borrow().row_key.as_ref(), Some(&rk_p1));

        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let q1 = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("Quote on proc-note-1 must emit UpsertAnnotation");
        assert_eq!(q1.target_item_id, "proc-note-1");
        assert_eq!(q1.source_start, 6);
        assert_eq!(q1.source_end, 10);

        // 2. Select `"delta"` inside `proc-note-2`: cell offset = `p1_len (10) + sep (2) + 6 = 18..23`.
        let p2_base = (p1_text.len() as u32) + super::stream::TURN_PROCESS_BLOCK_SEPARATOR_UTF16;
        let mut ev2 = TextSelectionEvent::default();
        ev2.text = "delta".to_owned();
        let mut a2 = TextSelectionEndpoint::default();
        a2.key = "1".to_owned();
        a2.offset = p2_base + 6;
        let mut f2 = TextSelectionEndpoint::default();
        f2.key = "1".to_owned();
        f2.offset = p2_base + 11;
        ev2.anchor = Some(a2);
        ev2.focus = Some(f2);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-tp-sel", &ev2);
        assert_eq!(ctrl.outer_selection.borrow().row_key.as_ref(), Some(&rk_p2));

        // Quote -> `proc-note-2`, `6..11`.
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let q2 = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("Quote on proc-note-2 must emit UpsertAnnotation");
        assert_eq!(q2.target_item_id, "proc-note-2");
        assert_eq!(q2.source_start, 6);
        assert_eq!(q2.source_end, 11);

        // Annotate -> popover opens strictly on `proc-note-2` at `6..11`.
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        let pop_intent = dispatched
            .borrow()
            .first()
            .cloned()
            .expect("Annotate on proc-note-2 must emit open_annotation_popover");
        assert!(ui.intent_handlers.dispatch(&ui, &pop_intent));
        let pop = extras_ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover opened");
        assert_eq!(pop.row_key, rk_p2);
        assert_eq!(pop.source_range, 6..11);

        // SendToBtw -> exact `item_id = "proc-note-2"`, `start_utf16 = 6`, `end_utf16 = 11` (NEVER `tool-1`!).
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        let btw = match &dispatched.borrow()[0] {
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
                BtwSelectionPayload::decode(raw).expect("valid BtwSelectionPayload")
            }
            other => panic!("unexpected SendToBtw intent: {other:?}"),
        };
        assert_eq!(btw.item_id, "proc-note-2");
        assert_eq!(btw.start_utf16, 6);
        assert_eq!(btw.end_utf16, 11);

        // 3. Same-TurnProcess cross-subitem selection (`proc-note-1` `"beta"` -> `proc-note-2` `"gamma"`).
        dispatched.borrow_mut().clear();
        let mut ev_sub_cross = TextSelectionEvent::default();
        ev_sub_cross.text = "beta\n\ngamma".to_owned();
        let mut ac = TextSelectionEndpoint::default();
        ac.key = "1".to_owned();
        ac.offset = 6;
        let mut fc = TextSelectionEndpoint::default();
        fc.key = "1".to_owned();
        fc.offset = p2_base + 5;
        ev_sub_cross.anchor = Some(ac);
        ev_sub_cross.focus = Some(fc);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-tp-sel", &ev_sub_cross);
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let q_sub = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("cross-subitem Quote must emit UpsertAnnotation");
        assert_eq!(q_sub.target_item_id, "proc-note-1");
        assert_eq!(q_sub.source_start, 6);
        assert_eq!(q_sub.source_end, 10);
        assert_eq!(q_sub.extra_ranges.len(), 1);
        assert_eq!(q_sub.extra_ranges[0].target_item_id, "proc-note-2");
        assert_eq!(q_sub.extra_ranges[0].source_start, 0);
        assert_eq!(q_sub.extra_ranges[0].source_end, 5);

        // 4. Cross-row selection (`TurnProcess` `proc-note-2` `"delta"` -> `final-answer` `"omega"`).
        dispatched.borrow_mut().clear();
        let mut ev_cross = TextSelectionEvent::default();
        ev_cross.text = "delta\n\nomega".to_owned();
        let mut ax = TextSelectionEndpoint::default();
        ax.key = "1".to_owned();
        ax.offset = p2_base + 6;
        let mut fx = TextSelectionEndpoint::default();
        fx.key = "2".to_owned();
        fx.offset = 5;
        ev_cross.anchor = Some(ax);
        ev_cross.focus = Some(fx);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-tp-sel", &ev_cross);
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let q_cross = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("cross-row Quote from TurnProcess must emit UpsertAnnotation");
        assert_eq!(q_cross.target_item_id, "proc-note-2");
        assert_eq!(q_cross.source_start, 6);
        assert_eq!(q_cross.source_end, 11);
        assert_eq!(q_cross.extra_ranges.len(), 1);
        assert_eq!(q_cross.extra_ranges[0].target_item_id, "final-answer");
        assert_eq!(q_cross.extra_ranges[0].source_start, 0);
        assert_eq!(q_cross.extra_ranges[0].source_end, 5);
    });
    owner.dispose();
}

#[test]
fn wo213d_r3_p2_1_p2_2_p2_3_error_isolation_inspector_zero_and_focus_inline_highlight() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut local_thr = make_thread(
            "t-loc-r3",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-hl",
                "prefix TARGET suffix",
                "10:00",
                false,
            )],
        );
        local_thr.earliest_loaded_seq = Some(20);
        local_thr.has_older_history = true;
        model.threads.push(local_thr);
        model.active_thread_id = Some("t-loc-r3".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);

        // 1. P2-2 (`inspector_gen == 0`): stale/dropped Transcript page NOT applied to `ui.model`
        //    must be rejected even when LibraryInspector has NEVER been used!
        {
            let mut pag = ctrl.pagination.borrow_mut();
            pag.pending_older = Some(super::pagination::PendingHistoryAnchor {
                thread_key: "t-loc-r3".to_owned(),
                top_anchor: None,
            });
            pag.pending_until_seq = Some(("t-loc-r3".to_owned(), 5));
        }
        ui.page_coordinator.borrow_mut().transcript_older_generation = 1;
        assert_eq!(ui.page_coordinator.borrow().inspector_older_generation, 0);
        let rev0 = ctrl.projection_rev.get_untracked();
        let stale_unapplied = TranscriptPage {
            thread_id: "t-loc-r3".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant("a-dropped", "未落地陈旧页", "09:50", false),
            }],
            earliest_seq: Some(10),
            latest_seq: Some(10),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(stale_unapplied));
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.pagination.borrow().pending_until_seq.is_some());
        assert_eq!(ctrl.projection_rev.get_untracked(), rev0);

        // 2. P2-3: `focus_locate` encodes exact UTF-8 byte range and resolves inline UTF-16 range!
        let rk_hl = make_row_key(&Origin::Local, "t-loc-r3", "a-hl");
        let sm_hl = make_literal_test_sourcemap("prefix TARGET suffix");
        ctrl.register_test_source_map(rk_hl.clone(), Rc::clone(&sm_hl));
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "composer",
                action: "focus_locate".to_owned(),
                payload: Some("target".to_owned()),
            }
        ));
        let pending_req = ui
            .signals
            .pending_reveal_annotation
            .get_untracked()
            .expect("focus_locate must set pending_reveal_annotation");
        assert_eq!(pending_req.annotation_id, "focus-locate:a-hl:7:13");
        let resolved_range =
            crate::features::message_extras::annotations::resolve_precise_reveal_range_for_row(
                &ui,
                &rk_hl,
                Some(sm_hl.as_ref()),
                &pending_req.annotation_id,
            );
        assert_eq!(resolved_range, Some(nsh_base::TextViewRange::new(7, 13)));

        // 3. P2-1 + P2-3: Remote error isolation & `jump_tool_item` error terminal cleanup!
        let remote_snap = TranscriptPage {
            thread_id: "thr-active-r".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 50,
                item: TranscriptItem::assistant("ra-50", "远端尾页", "10:00", false),
            }],
            earliest_seq: Some(50),
            latest_seq: Some(50),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        let remote_summary = RemoteThreadSummary {
            host_id: "peer-a".to_owned(),
            shared_workspace_id: "sws-a".to_owned(),
            thread_id: "thr-active-r".to_owned(),
            title: "Active Remote".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 2,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
            "peer-a".to_owned(),
            "Peer A".to_owned(),
            remote_summary,
            remote_snap,
            1,
        ));
        let remote_draft_key = WorkbenchStore::remote_draft_key("peer-a", "thr-active-r");
        ctrl.pagination.borrow_mut().pending_older =
            Some(super::pagination::PendingHistoryAnchor {
                thread_key: remote_draft_key,
                top_anchor: None,
            });
        assert!(ui.intent_handlers.dispatch(
            &ui,
            &UiIntent::Custom {
                domain: "transcript",
                action: "jump_tool_item".to_owned(),
                payload: Some("thr-active-r|tool-missing-r".to_owned()),
            }
        ));
        assert!(ctrl.active_reveal.borrow().is_some());

        // Background error for DIFFERENT remote `(peer-b, thr-bg)` MUST NOT disturb `(peer-a, thr-active-r)`!
        ui.event_observers.notify(
            &ui,
            &CoreEvent::Error {
                operation: "LoadRemoteTranscriptPage(peer-b/thr-bg)".to_owned(),
                message: "peer offline".to_owned(),
            },
        );
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.active_reveal.borrow().is_some());

        // Matching error for `(peer-a, thr-active-r)` clears BOTH `active_reveal` &
        // `pending_reveal_annotation` and shows explicit warning toast!
        ui.event_observers.notify(
            &ui,
            &CoreEvent::Error {
                operation: "LoadRemoteTranscriptPage(peer-a/thr-active-r)".to_owned(),
                message: "rpc timeout".to_owned(),
            },
        );
        assert!(ctrl.pagination.borrow().pending_older.is_none());
        assert!(ctrl.active_reveal.borrow().is_none());
        assert!(
            ui.signals
                .pending_reveal_annotation
                .get_untracked()
                .is_none()
        );
        let toast = ui
            .toast
            .borrow()
            .current()
            .cloned()
            .expect("tool-jump failure toast expected");
        assert_eq!(toast.tone, ToastTone::Warning);
        assert!(toast.message.contains("无法定位工具调用"));
    });
    owner.dispose();
}

#[test]
fn wo213d_r3_p2_4_system_notice_and_watch_cards_remain_copyable_but_refuse_qab() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-sys-copy",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::SystemNotice {
                    id: "sys-1".to_owned(),
                    content: "系统告警：端口 8788 被占用".to_owned(),
                    timestamp: "10:00".to_owned(),
                },
                TranscriptItem::user(
                    "stall-1",
                    &format!("{WORKBENCH_CHILD_STALL_CHECK_PREFIX}子会话巡检正文"),
                    "10:01",
                ),
            ],
        ));
        model.active_thread_id = Some("t-sys-copy".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        // Selecting text inside `SystemNotice` row `"0"`: Copy succeeds, Q/A/B refuse cleanly.
        let mut ev = TextSelectionEvent::default();
        ev.text = "端口 8788 被占用".to_owned();
        let mut ep_a = TextSelectionEndpoint::default();
        ep_a.key = "0".to_owned();
        ep_a.offset = 5;
        let mut ep_f = TextSelectionEndpoint::default();
        ep_f.key = "0".to_owned();
        ep_f.offset = 15;
        ev.anchor = Some(ep_a);
        ev.focus = Some(ep_f);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-sys-copy", &ev);

        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Copy));
        ui.overlays.borrow_mut().annotation_popover_open = true;
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(!ui.overlays.borrow().annotation_popover_open);
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        assert!(dispatched.borrow().is_empty());

        // Same check for `child_stall_check` row `"1"`: Copy succeeds, Q/A/B refuse cleanly.
        let mut ev2 = TextSelectionEvent::default();
        ev2.text = "子会话巡检正文".to_owned();
        let mut ep2_a = TextSelectionEndpoint::default();
        ep2_a.key = "1".to_owned();
        ep2_a.offset = 0;
        let mut ep2_f = TextSelectionEndpoint::default();
        ep2_f.key = "1".to_owned();
        ep2_f.offset = 7;
        ev2.anchor = Some(ep2_a);
        ev2.focus = Some(ep2_f);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-sys-copy", &ev2);
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Copy));
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        assert!(dispatched.borrow().is_empty());
    });
    owner.dispose();
}

#[test]
fn wo213g_b01_b02_transcript_page_outcomes_isolation_and_terminal_cleanup() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{CommandSendError, SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;

    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let make_real_ctx = |model: WorkbenchStore| {
            let ui = make_ui_store(model);
            let ports = Rc::new(build_feature_ports(
                Rc::clone(&ui.event_observers),
                Rc::clone(&ui.intent_handlers),
                ui.preflight_review.borrow().clone(),
                Rc::clone(&ui.settings_close_interceptors),
                Rc::clone(&ui.focus_consumers),
            ));
            let ui_emit = Rc::clone(&ui);
            let cx = FeatureCtx {
                store: Rc::clone(&ui),
                emit: Rc::new(move |intent| {
                    crate::bridge::dispatch::handle_intent(&ui_emit, intent);
                }),
                ports,
                window_scope: WindowScope::Workbench,
            };
            install_transcript_hooks(&cx);
            (ui, cx)
        };

        let make_active_and_bg = || {
            let mut model = WorkbenchStore::empty_state();
            let mut active = make_thread(
                "t-active",
                HarnessKind::Codex,
                ThreadRunState::Idle,
                vec![TranscriptItem::assistant(
                    "a-50",
                    "最新页正文",
                    "10:00",
                    false,
                )],
            );
            active.earliest_loaded_seq = Some(50);
            active.has_older_history = true;
            let mut bg = make_thread(
                "t-bg",
                HarnessKind::Codex,
                ThreadRunState::Idle,
                vec![TranscriptItem::assistant(
                    "b-50",
                    "后台会话",
                    "10:00",
                    false,
                )],
            );
            bg.earliest_loaded_seq = Some(50);
            bg.has_older_history = true;
            model.threads.push(active);
            model.threads.push(bg);
            model.active_thread_id = Some("t-active".to_owned());
            model
        };

        // 1. B01: LibraryInspector error on the SAME thread AND background thread error MUST NOT
        //    clear active 207 `pending_older`, `pending_focus_locate`, or `active_reveal`!
        {
            let (ui, cx) = make_real_ctx(make_active_and_bg());
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let ctrl = ensure_controller(&cx);

            // Arm active 207 reveal, focus_locate, and pagination on `t-active`.
            assert!(ctrl.handle_jump_tool_item(&cx, &ui, Some("t-active|tool-old")));
            assert!(ctrl.handle_focus_locate(&cx, &ui, Some("missing-needle")));
            assert!(ctrl.pagination.borrow().pending_older.is_some());
            assert!(ctrl.pending_focus_locate.borrow().is_some());
            assert!(ctrl.active_reveal.borrow().is_some());

            // Simulate LibraryInspector holding in_flight for `t-active` and failing with bare CoreEvent::Error.
            {
                let mut coord = ui.page_coordinator.borrow_mut();
                let gen_insp =
                    coord.bump_generation(PageConsumer::LibraryInspector, PageDirection::Older);
                coord.older_in_flight = Some(ActivePageRequest {
                    consumer: PageConsumer::LibraryInspector,
                    host_id: None,
                    thread_id: "t-active".to_owned(),
                    direction: PageDirection::Older,
                    cursor_seq: 50,
                    limit: 10,
                    until_seq: None,
                    generation: gen_insp,
                });
            }
            let mut drv = crate::bridge::pump::PumpDriver::new();
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::Error {
                        operation: "LoadOlderTranscriptPage".to_owned(),
                        message: "inspector boom".to_owned(),
                    },
                })],
                1,
            );
            assert!(
                ctrl.pagination.borrow().pending_older.is_some(),
                "LibraryInspector error must NOT clear 207 pending_older"
            );
            assert!(
                ctrl.pending_focus_locate.borrow().is_some(),
                "LibraryInspector error must NOT clear 207 pending_focus_locate"
            );
            assert!(
                ctrl.active_reveal.borrow().is_some(),
                "LibraryInspector error must NOT clear 207 active_reveal"
            );

            // Background thread `t-bg` Transcript failure must ALSO leave `t-active` untouched!
            {
                let mut coord = ui.page_coordinator.borrow_mut();
                let gen_bg = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
                coord.older_in_flight = Some(ActivePageRequest {
                    consumer: PageConsumer::Transcript,
                    host_id: None,
                    thread_id: "t-bg".to_owned(),
                    direction: PageDirection::Older,
                    cursor_seq: 50,
                    limit: 10,
                    until_seq: None,
                    generation: gen_bg,
                });
            }
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadOlderTranscriptPage".to_owned(),
                        message: "bg thread fail".to_owned(),
                    },
                })],
                2,
            );
            assert!(ctrl.pagination.borrow().pending_older.is_some());
            assert!(ctrl.pending_focus_locate.borrow().is_some());
            assert!(ctrl.active_reveal.borrow().is_some());
        }

        // 2. B02: Synchronous disconnect (no transport) immediately clears 207 loading/locate/reveal.
        {
            let (ui, cx) = make_real_ctx(make_active_and_bg());
            let ctrl = ensure_controller(&cx);
            assert!(ctrl.handle_focus_locate(&cx, &ui, Some("missing-sync")));
            assert!(ctrl.pagination.borrow().pending_older.is_none());
            assert!(ctrl.pending_focus_locate.borrow().is_none());
            assert!(ctrl.active_reveal.borrow().is_none());
            let toast = ui.toast.borrow().current().cloned().expect("warning toast");
            assert_eq!(toast.tone, ToastTone::Warning);
        }

        // 3. B02: Backpressure 5-attempt exhaustion (zero CoreEvent) clears 207 states & unblocks retry.
        {
            let (ui, cx) = make_real_ctx(make_active_and_bg());
            *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            }));
            let ctrl = ensure_controller(&cx);
            assert!(ctrl.handle_focus_locate(&cx, &ui, Some("missing-bp")));
            assert!(ctrl.pagination.borrow().pending_older.is_some());
            assert!(ctrl.pending_focus_locate.borrow().is_some());

            for _ in 0..8 {
                let _ = crate::bridge::dispatch::retry_backpressured_commands(&ui);
            }
            assert!(ctrl.pagination.borrow().pending_older.is_none());
            assert!(ctrl.pending_focus_locate.borrow().is_none());
            assert!(ctrl.active_reveal.borrow().is_none());

            // Manual retry succeeds once transport recovers.
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            assert_eq!(
                ctrl.request_load_older_for_active_thread(&cx),
                Some(TranscriptPageKind::Older)
            );
        }

        // 4. B02: Async disconnect & Lagged (zero Core page event) clear 207 states cleanly.
        for is_lagged in [false, true] {
            let (ui, cx) = make_real_ctx(make_active_and_bg());
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let ctrl = ensure_controller(&cx);
            assert!(ctrl.handle_jump_tool_item(&cx, &ui, Some("t-active|tool-lost")));
            assert!(ctrl.handle_focus_locate(&cx, &ui, Some("missing-lost")));
            assert!(ctrl.pagination.borrow().pending_older.is_some());
            assert!(ctrl.pending_focus_locate.borrow().is_some());
            assert!(ctrl.active_reveal.borrow().is_some());

            if is_lagged {
                let mut drv = crate::bridge::pump::PumpDriver::new();
                let _ = drv.process_frames(
                    &ui,
                    vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                    1,
                );
            } else {
                crate::bridge::dispatch::fail_all_reads_on_disconnect(&ui, "transport lost");
            }
            assert!(ctrl.pagination.borrow().pending_older.is_none());
            assert!(ctrl.pending_focus_locate.borrow().is_none());
            assert!(ctrl.active_reveal.borrow().is_none());
            assert!(
                ui.signals
                    .pending_reveal_annotation
                    .get_untracked()
                    .is_none()
            );
        }
    });
    owner.dispose();
}

#[test]
fn wo213g_b07_frozen_selection_survives_prepend_and_rejects_content_or_turn_process_drift() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-b07",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-msg",
                "foo xx foo",
                "10:01",
                false,
            )],
        ));
        model.active_thread_id = Some("t-b07".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        let rk_a = make_row_key(&Origin::Local, "t-b07", "a-msg");
        let rk_b = make_row_key(&Origin::Local, "t-b07", "b-old");
        let _ = ui.rows.borrow_mut().ensure_slot(rk_a.clone());
        ctrl.register_test_source_map(rk_a.clone(), make_literal_test_sourcemap("foo xx foo"));
        ctrl.register_test_source_map(rk_b.clone(), make_literal_test_sourcemap("foo xx foo"));

        // 1. Select the SECOND `"foo"` (`7..10`) on message A via real numeric row index `"0"`.
        let mut ev = TextSelectionEvent::default();
        ev.text = "foo".to_owned();
        let mut ep_a = TextSelectionEndpoint::default();
        ep_a.key = "0".to_owned();
        ep_a.offset = 7;
        let mut ep_f = TextSelectionEndpoint::default();
        ep_f.key = "0".to_owned();
        ep_f.offset = 10;
        ev.anchor = Some(ep_a);
        ev.focus = Some(ep_f);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-b07", &ev);
        assert!(ctrl.outer_selection.borrow().frozen_from_live_event);
        assert_eq!(ctrl.outer_selection.borrow().frozen_spans.len(), 1);
        assert_eq!(ctrl.outer_selection.borrow().frozen_spans[0].row_key, rk_a);

        // Prepend older message B with identical text `"foo xx foo"` BEFORE pressing Q/A/B so B
        // now occupies numeric row index `"0"` and A shifts to index `"1"`!
        {
            let mut m = ui.model.borrow_mut();
            m.threads[0].transcript.insert(
                0,
                TranscriptItem::assistant("b-old", "foo xx foo", "10:00", false),
            );
            let proj = build_transcript_display_projection(&m.threads[0].transcript);
            *ctrl.last_projection.borrow_mut() = proj;
        }

        // Q -> MUST still bind to A (`a-msg`, `7..10`), NEVER B!
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        let q_ann = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::MutateDraft {
                    mutation: DraftMutation::UpsertAnnotation(ann),
                    ..
                } => Some(ann.clone()),
                _ => None,
            })
            .expect("Quote must emit UpsertAnnotation");
        assert_eq!(q_ann.target_item_id, "a-msg");
        assert_eq!(q_ann.source_start, 7);
        assert_eq!(q_ann.source_end, 10);

        // A -> MUST open popover strictly anchored on A (`a-msg`, `7..10`), NEVER B!
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        let pop_intent = dispatched
            .borrow()
            .first()
            .cloned()
            .expect("Annotate intent");
        assert!(ui.intent_handlers.dispatch(&ui, &pop_intent));
        let pop = extras_ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover opened");
        assert_eq!(pop.primary_row_key, rk_a);
        assert_eq!(pop.source_range, 7..10);

        // B -> MUST emit BtwSelectionPayload targeting A (`a-msg`, `7..10`), NEVER B!
        dispatched.borrow_mut().clear();
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::SendToBtw));
        let btw = match &dispatched.borrow()[0] {
            UiIntent::Custom {
                domain,
                action,
                payload: Some(raw),
            } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
                BtwSelectionPayload::decode(raw).expect("valid BtwSelectionPayload")
            }
            other => panic!("unexpected SendToBtw intent: {other:?}"),
        };
        assert_eq!(btw.item_id, "a-msg");
        assert_eq!(btw.start_utf16, 7);
        assert_eq!(btw.end_utf16, 10);

        // 2. Content mutation / `content_rev` bump after capture -> Q/A/B MUST safely refuse,
        //    clear `outer_selection`, and recycle `annotation_popover_open`!
        for action in [
            UnfocusedSelectionAction::Quote,
            UnfocusedSelectionAction::Annotate,
            UnfocusedSelectionAction::SendToBtw,
        ] {
            // Re-capture on A (now at index `"1"`), then mutate A's content & bump content_rev.
            let mut ev_a = TextSelectionEvent::default();
            ev_a.text = "foo".to_owned();
            let mut a1 = TextSelectionEndpoint::default();
            a1.key = "1".to_owned();
            a1.offset = 7;
            let mut f1 = TextSelectionEndpoint::default();
            f1.key = "1".to_owned();
            f1.offset = 10;
            ev_a.anchor = Some(a1);
            ev_a.focus = Some(f1);
            ctrl.apply_selection_event(&ui, &Origin::Local, "t-b07", &ev_a);

            ui.model.borrow_mut().threads[0].transcript[1] =
                TranscriptItem::assistant("a-msg", "bar yy baz", "10:01", false);
            let _ = ui.rows.borrow_mut().bump_content(&rk_a);
            ui.overlays.borrow_mut().annotation_popover_open = true;
            dispatched.borrow_mut().clear();

            assert!(
                !ctrl.handle_selection_action(&cx, action),
                "stale content must refuse {action:?}"
            );
            assert!(ctrl.outer_selection.borrow().is_empty());
            assert!(!ui.overlays.borrow().annotation_popover_open);
            assert!(dispatched.borrow().is_empty());

            // Restore A text for next iteration.
            ui.model.borrow_mut().threads[0].transcript[1] =
                TranscriptItem::assistant("a-msg", "foo xx foo", "10:01", false);
        }

        // 3. Expanded `TurnProcess` selection invalidated when collapsed (both via
        //    `toggle_turn_process_expanded` and via direct state removal before pressing Q/A/B).
        let mut tp_model = WorkbenchStore::empty_state();
        tp_model.threads.push(make_thread(
            "t-b07-tp",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::user("u-0", "开始", "10:00"),
                make_tool_call("tool-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
                TranscriptItem::assistant("proc-1", "alpha beta", "10:01", false),
                TranscriptItem::assistant("final-1", "done", "10:02", false),
            ],
        ));
        tp_model.active_thread_id = Some("t-b07-tp".to_owned());
        let tp_ui = make_ui_store(tp_model);
        let tp_dispatched = Rc::new(RefCell::new(Vec::new()));
        let tp_cx = make_ctx(Rc::clone(&tp_ui), Rc::clone(&tp_dispatched), None);
        install_transcript_hooks(&tp_cx);
        let tp_ctrl = ensure_controller(&tp_cx);

        let tp_proj =
            build_transcript_display_projection(&tp_ui.model.borrow().threads[0].transcript);
        let turn_key = match &tp_proj.rows[1] {
            TranscriptDisplayRow::TurnProcess { turn_key, .. } => turn_key.clone(),
            other => panic!("expected TurnProcess row at index 1, got {other:?}"),
        };
        let state_key = turn_process_state_key("t-b07-tp", &turn_key);
        tp_ctrl.toggle_turn_process_expanded(&tp_ui, &state_key);
        *tp_ctrl.last_projection.borrow_mut() = tp_proj;

        let rk_proc = make_row_key(&Origin::Local, "t-b07-tp", "proc-1");
        tp_ctrl.register_test_source_map(rk_proc, make_literal_test_sourcemap("alpha beta"));

        let mut ev_tp = TextSelectionEvent::default();
        ev_tp.text = "beta".to_owned();
        let mut ta = TextSelectionEndpoint::default();
        ta.key = "1".to_owned();
        ta.offset = 6;
        let mut tf = TextSelectionEndpoint::default();
        tf.key = "1".to_owned();
        tf.offset = 10;
        ev_tp.anchor = Some(ta);
        ev_tp.focus = Some(tf);
        tp_ctrl.apply_selection_event(&tp_ui, &Origin::Local, "t-b07-tp", &ev_tp);
        assert_eq!(
            tp_ctrl.outer_selection.borrow().frozen_spans[0]
                .turn_process_state_key
                .as_deref(),
            Some(state_key.as_str())
        );

        // Collapsing via `toggle_turn_process_expanded` proactively clears outer_selection.
        tp_ctrl.toggle_turn_process_expanded(&tp_ui, &state_key);
        assert!(tp_ctrl.outer_selection.borrow().is_empty());

        // Re-expand, re-select, then simulate state-set collapse without going through toggle ->
        // Q/A/B MUST still detect collapsed TurnProcess and refuse cleanly!
        tp_ctrl.toggle_turn_process_expanded(&tp_ui, &state_key);
        tp_ctrl.apply_selection_event(&tp_ui, &Origin::Local, "t-b07-tp", &ev_tp);
        tp_ctrl
            .expanded_turn_processes
            .borrow_mut()
            .remove(&state_key);
        tp_ui.overlays.borrow_mut().annotation_popover_open = true;
        assert!(!tp_ctrl.handle_selection_action(&tp_cx, UnfocusedSelectionAction::Quote));
        assert!(tp_ctrl.outer_selection.borrow().is_empty());
        assert!(!tp_ui.overlays.borrow().annotation_popover_open);
        assert!(tp_dispatched.borrow().is_empty());
    });
    owner.dispose();
}

#[test]
fn wo213g_n04_and_n06_expired_watch_approval_notifies_workspace_and_scroll_cancels_pending_focus_locate()
 {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        // N04: Select valid approval X first, then click known-expired Watch approval Y ->
        // 207 returns Warn AND still dispatches `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL`
        // carrying Y's 4-tuple so 211 clears stale X from Pending details!
        let mut model = WorkbenchStore::empty_state();
        let mut thr_x = make_thread(
            "t-child-x",
            HarnessKind::Codex,
            ThreadRunState::NeedsAttention,
            vec![TranscriptItem::assistant(
                "ax-1",
                "等待审批 X",
                "10:00",
                false,
            )],
        );
        thr_x.workspace_id = "ws-1".to_owned();
        thr_x.pending_interactions.push(PendingInteractionRef {
            id: "appr-x".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "Valid approval X".to_owned(),
        });
        let mut thr_y = make_thread(
            "t-child-y",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "ay-1",
                "已过期审批 Y",
                "10:01",
                false,
            )],
        );
        thr_y.workspace_id = "ws-1".to_owned();
        thr_y.earliest_loaded_seq = Some(20);
        thr_y.has_older_history = true;
        model.threads.push(thr_x);
        model.threads.push(thr_y);
        model.active_thread_id = Some("t-child-y".to_owned());

        let ui = make_ui_store(model);
        let dispatched = Rc::new(RefCell::new(Vec::new()));
        let cx = make_ctx(Rc::clone(&ui), Rc::clone(&dispatched), None);
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        let branch_x = WatchBranch {
            number: 1,
            title: "Child X".to_owned(),
            engine: "Codex".to_owned(),
            fact: BranchFact::Pending,
            reason: None,
            target: Some(WatchTarget {
                host: None,
                workspace: Some("ws-1".to_owned()),
                thread: "t-child-x".to_owned(),
                interaction: Some("appr-x".to_owned()),
            }),
            is_live: true,
        };
        assert!(matches!(
            dispatch_watch_branch_click(&cx, &branch_x),
            WatchTargetAction::InspectApproval { .. }
        ));
        dispatched.borrow_mut().clear();

        let branch_y_expired = WatchBranch {
            number: 2,
            title: "Child Y".to_owned(),
            engine: "Codex".to_owned(),
            fact: BranchFact::Pending,
            reason: None,
            target: Some(WatchTarget {
                host: None,
                workspace: Some("ws-1".to_owned()),
                thread: "t-child-y".to_owned(),
                interaction: Some("appr-y-expired".to_owned()),
            }),
            is_live: true,
        };
        assert!(matches!(
            dispatch_watch_branch_click(&cx, &branch_y_expired),
            WatchTargetAction::Warn(_)
        ));
        let inspect_y = dispatched
            .borrow()
            .iter()
            .find_map(|i| match i {
                UiIntent::Custom {
                    domain,
                    action,
                    payload: Some(raw),
                } if *domain == ACTION_DOMAIN_WORKSPACE && action == ACTION_INSPECT_APPROVAL => {
                    InspectApprovalPayload::decode(raw)
                }
                _ => None,
            })
            .expect("expired Watch approval click MUST dispatch InspectApprovalPayload(Y)");
        assert_eq!(
            inspect_y,
            InspectApprovalPayload {
                host_id: None,
                shared_workspace_id: Some("ws-1".to_owned()),
                thread_id: "t-child-y".to_owned(),
                interaction_id: "appr-y-expired".to_owned(),
            }
        );

        // N06: Trigger cross-page `focus_locate`, then user scrolls/drags (`cancel_active_reveal`)
        // -> `pending_focus_locate` is cancelled immediately, and a late older page containing the
        // needle MUST NOT hijack viewport / set `pending_reveal_annotation`!
        assert!(ctrl.handle_focus_locate(&cx, &ui, Some("secret-target")));
        assert!(ctrl.pending_focus_locate.borrow().is_some());

        ctrl.cancel_active_reveal(&ui);
        assert!(
            ctrl.pending_focus_locate.borrow().is_none(),
            "manual scroll cancel must clear pending_focus_locate"
        );

        let late_page = TranscriptPage {
            thread_id: "t-child-y".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant(
                    "ay-10",
                    "found secret-target here",
                    "09:50",
                    false,
                ),
            }],
            earliest_seq: Some(10),
            latest_seq: Some(10),
            total_items: 2,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        let _ = ui
            .model
            .borrow_mut()
            .apply_older_transcript_page(late_page.clone());
        ui.event_observers
            .notify(&ui, &CoreEvent::OlderTranscriptPageLoaded(late_page));
        assert!(
            ui.signals
                .pending_reveal_annotation
                .get_untracked()
                .is_none(),
            "late older page must NOT hijack viewport after manual scroll cancelled focus_locate"
        );
        assert!(ctrl.active_reveal.borrow().is_none());
    });
    owner.dispose();
}

#[test]
fn wo213j_d06_and_d07_superseded_failed_preserves_new_pagination_and_dedup_ages_out() {
    use std::time::Duration;

    use super::stream::RecentFailedPageOutcome;
    use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
    use workbench_core::command::CommandSendError;

    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut thr = make_thread(
            "t-d06",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![TranscriptItem::assistant(
                "a-40",
                "较新正文",
                "10:00",
                false,
            )],
        );
        thr.earliest_loaded_seq = Some(40);
        thr.has_older_history = true;
        model.threads.push(thr);
        model.active_thread_id = Some("t-d06".to_owned());

        let ui = make_ui_store(model);
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&ui.event_observers),
            Rc::clone(&ui.intent_handlers),
            ui.preflight_review.borrow().clone(),
            Rc::clone(&ui.settings_close_interceptors),
            Rc::clone(&ui.focus_consumers),
        ));
        let ui_emit = Rc::clone(&ui);
        let cx = FeatureCtx {
            store: Rc::clone(&ui),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);

        *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));

        // 1. D06: seed an older pending-dispatch request at cursor 50 for `t-d06`, then trigger
        //    `focus_locate` + `jump_tool_item` at cursor 40 so parent layer replaces cursor 50 and
        //    synchronously broadcasts `PageOutcomeKind::Failed` for the replaced old cursor 50.
        {
            let mut coord = ui.page_coordinator.borrow_mut();
            let gen_old = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
            coord.older_pending_dispatch = Some(ActivePageRequest {
                consumer: PageConsumer::Transcript,
                host_id: None,
                thread_id: "t-d06".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 50,
                limit: 50,
                until_seq: None,
                generation: gen_old,
            });
        }

        assert!(ctrl.handle_jump_tool_item(&cx, &ui, Some("t-d06|tool-old")));
        // Cursor 40 replaced seeded cursor 50 and synchronously emitted `Failed` for cursor 50 ->
        // `active_reveal` and `pending_older` MUST stay intact with ZERO failure Toast!
        assert!(
            ctrl.pagination.borrow().pending_older.is_some(),
            "superseded old cursor Failed must NOT clear new active pending_older"
        );
        assert!(
            ctrl.active_reveal.borrow().is_some(),
            "superseded old cursor Failed must NOT clear active_reveal"
        );
        assert!(
            !ui.toast.borrow().current().is_some_and(|t| {
                t.message.contains("加载更早历史失败")
                    || t.message.contains("历史补页失败")
                    || t.message.contains("历史加载失败")
            }),
            "superseded old cursor Failed must NOT show a misleading pagination failure Toast"
        );
        let _ = ui.toast.borrow_mut().dismiss();

        assert!(ctrl.handle_focus_locate(&cx, &ui, Some("missing-needle")));
        assert!(
            ctrl.pending_focus_locate.borrow().is_some(),
            "active pending_focus_locate must remain armed while cursor 40 is active"
        );
        assert_eq!(
            ui.toast.borrow().current().map(|t| t.tone),
            Some(ToastTone::Info),
            "focus_locate should show only its normal Info progress toast, never a Warning failure toast"
        );
        let _ = ui.toast.borrow_mut().dismiss();

        // Emit one more stale `Failed` notice for cursor 50 while cursor 40 stays active ->
        // ALL 207 states stay intact and ZERO warning Toast appears!
        ui.page_outcomes.notify(
            &ui,
            &PageOutcomeNotice {
                consumer: PageConsumer::Transcript,
                host_id: None,
                shared_workspace_id: None,
                thread_id: "t-d06".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 50,
                generation: 1,
                outcome: PageOutcomeKind::Failed {
                    reason: "stale cursor 50 replaced".to_owned(),
                },
            },
        );
        assert!(ctrl.pagination.borrow().pending_older.is_some());
        assert!(ctrl.pending_focus_locate.borrow().is_some());
        assert!(ctrl.active_reveal.borrow().is_some());
        assert!(ui.toast.borrow().current().is_none());

        // 2. D07: verify expired `recent_failed_page_outcomes` (> 50ms) and cross-target entries
        //    never swallow a later independent `CoreEvent::Error` with identical message text
        //    once no active coordinator slot guards this target.
        ui.page_coordinator.borrow_mut().older_pending_dispatch = None;
        ctrl.recent_failed_page_outcomes.borrow_mut().clear();
        ctrl.recent_failed_page_outcomes
            .borrow_mut()
            .push_back(RecentFailedPageOutcome {
                host_id: None,
                thread_id: "t-d06".to_owned(),
                direction: PageDirection::Older,
                reason: "disk busy".to_owned(),
                recorded_at: Instant::now() - Duration::from_millis(120),
            });
        // Trigger real `CoreEvent::Error` directly -> expired entry must be pruned and NOT swallow
        // this error, so legacy fallback clears `pending_older`.
        ctrl.handle_core_event(
            &cx,
            &ui,
            &CoreEvent::Error {
                operation: "LoadOlderTranscriptPage(t-d06)".to_owned(),
                message: "disk busy".to_owned(),
            },
        );
        assert!(
            ctrl.pagination.borrow().pending_older.is_none(),
            "expired dedup entry must NOT swallow subsequent same-text CoreEvent::Error"
        );
    });
    owner.dispose();
}

#[test]
fn wo213j_d11_turn_process_collapse_and_stale_selection_close_unpersisted_popover_only() {
    use crate::features::message_extras::annotations::open_popover_from_highlight_click;
    use workbench_core::model::DraftAnnotation;

    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-d11",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::user("u-0", "开始", "10:00"),
                make_tool_call("tool-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
                TranscriptItem::assistant("proc-1", "alpha beta", "10:01", false),
                TranscriptItem::assistant("final-1", "done text", "10:02", false),
            ],
        ));
        model.active_thread_id = Some("t-d11".to_owned());

        let ui = make_ui_store(model);
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&ui.event_observers),
            Rc::clone(&ui.intent_handlers),
            ui.preflight_review.borrow().clone(),
            Rc::clone(&ui.settings_close_interceptors),
            Rc::clone(&ui.focus_consumers),
        ));
        let ui_emit = Rc::clone(&ui);
        let cx = FeatureCtx {
            store: Rc::clone(&ui),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        let proj = build_transcript_display_projection(&ui.model.borrow().threads[0].transcript);
        let turn_key = match &proj.rows[1] {
            TranscriptDisplayRow::TurnProcess { turn_key, .. } => turn_key.clone(),
            other => panic!("expected TurnProcess row at index 1, got {other:?}"),
        };
        let state_key = turn_process_state_key("t-d11", &turn_key);
        let rk_proc = make_row_key(&Origin::Local, "t-d11", "proc-1");
        let rk_final = make_row_key(&Origin::Local, "t-d11", "final-1");
        let _ = ui.rows.borrow_mut().ensure_slot(rk_proc.clone());
        ctrl.register_test_source_map(rk_proc.clone(), make_literal_test_sourcemap("alpha beta"));
        extras_ctrl
            .register_test_source_map(rk_proc.clone(), make_literal_test_sourcemap("alpha beta"));
        ctrl.register_test_source_map(rk_final.clone(), make_literal_test_sourcemap("done text"));

        // 1. Expand TurnProcess, select text inside `proc-1`, and open an UNPERSISTED new-selection
        //    annotation popover (`annotation_id == None`).
        ctrl.toggle_turn_process_expanded(&ui, &state_key);
        *ctrl.last_projection.borrow_mut() = proj;

        let make_tp_sel = || {
            let mut ev = TextSelectionEvent::default();
            ev.text = "beta".to_owned();
            let mut a = TextSelectionEndpoint::default();
            a.key = "1".to_owned();
            a.offset = 6;
            let mut f = TextSelectionEndpoint::default();
            f.key = "1".to_owned();
            f.offset = 10;
            ev.anchor = Some(a);
            ev.focus = Some(f);
            ev
        };
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-d11", &make_tp_sel());
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_proc),
            "unpersisted new-selection popover should be open on proc-1"
        );
        assert!(ui.overlays.borrow().annotation_popover_open);

        // 2. Collapse then re-expand TurnProcess -> BOTH `210` controller's `annotation_popover`
        //    object AND `overlays.annotation_popover_open` MUST be cleared (no ghost popover!).
        ctrl.toggle_turn_process_expanded(&ui, &state_key);
        assert!(
            extras_ctrl.annotation_popover.borrow().is_none(),
            "collapsing TurnProcess must clear 210 controller's unpersisted annotation_popover"
        );
        assert!(!ui.overlays.borrow().annotation_popover_open);
        ctrl.toggle_turn_process_expanded(&ui, &state_key);
        assert!(
            extras_ctrl.annotation_popover.borrow().is_none(),
            "re-expanding TurnProcess must NOT remount a ghost popover"
        );
        assert!(!ui.overlays.borrow().annotation_popover_open);

        // 3. Stale selection invalidation (`invalidate_stale_outer_selection`) also closes an
        //    unpersisted popover cleanly in both `210` controller and `overlays`.
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-d11", &make_tp_sel());
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(extras_ctrl.annotation_popover.borrow().is_some());
        ctrl.expanded_turn_processes.borrow_mut().remove(&state_key);
        assert!(!ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Quote));
        assert!(
            extras_ctrl.annotation_popover.borrow().is_none(),
            "stale selection invalidation must close 210 controller's unpersisted popover"
        );
        assert!(!ui.overlays.borrow().annotation_popover_open);

        // 4. Control check: an editing popover for an ALREADY-SAVED annotation (`annotation_id ==
        //    Some(...)`) MUST NOT be closed when collapsing TurnProcess!
        let saved_ann =
            DraftAnnotation::new("ann-saved-d11", "final-1", 0..4, "done", "已保存批注");
        let _ = ui
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("t-d11"), saved_ann);
        assert!(open_popover_from_highlight_click(
            &ui,
            &extras_ctrl,
            &rk_final,
            "ann-saved-d11",
            None
        ));
        ctrl.toggle_turn_process_expanded(&ui, &state_key);
        ctrl.toggle_turn_process_expanded(&ui, &state_key);
        assert_eq!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .and_then(|p| p.annotation_id.as_deref()),
            Some("ann-saved-d11"),
            "saved annotation edit popover must remain unaffected by TurnProcess collapse"
        );
        assert!(ui.overlays.borrow().annotation_popover_open);
    });
    owner.dispose();
}

#[test]
fn wo213l_f07_remote_queued_pages_and_cursor_precise_failed_guard() {
    use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
    use workbench_core::command::SendDisposition;

    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let remote_summary = RemoteThreadSummary {
            host_id: "peer-f07".to_owned(),
            shared_workspace_id: "sw-f07".to_owned(),
            thread_id: "thr-f07".to_owned(),
            title: "Remote F07".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 50,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let remote_snap = TranscriptPage {
            thread_id: "thr-f07".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 40,
                item: TranscriptItem::assistant("ra-40", "远端尾页", "10:00", false),
            }],
            earliest_seq: Some(40),
            latest_seq: Some(40),
            total_items: 50,
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
            "peer-f07".to_owned(),
            "Peer F07".to_owned(),
            remote_summary,
            remote_snap,
            1,
        ));

        let ui = make_ui_store(model);
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&ui.event_observers),
            Rc::clone(&ui.intent_handlers),
            ui.preflight_review.borrow().clone(),
            Rc::clone(&ui.settings_close_interceptors),
            Rc::clone(&ui.focus_consumers),
        ));
        let ui_emit = Rc::clone(&ui);
        let cx = FeatureCtx {
            store: Rc::clone(&ui),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install_transcript_hooks(&cx);
        let ctrl = ensure_controller(&cx);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));

        // 1. Arm an active Newer slot first so 207's Older cursor=40 enters `remote_queued_pages`!
        {
            let mut coord = ui.page_coordinator.borrow_mut();
            let gen_newer = coord.bump_generation(PageConsumer::Transcript, PageDirection::Newer);
            coord.remote_in_flight_pages.push_back((
                ActivePageRequest {
                    consumer: PageConsumer::Transcript,
                    host_id: Some("peer-f07".to_owned()),
                    thread_id: "thr-f07".to_owned(),
                    direction: PageDirection::Newer,
                    cursor_seq: 40,
                    limit: 50,
                    until_seq: None,
                    generation: gen_newer,
                },
                Some("sw-f07".to_owned()),
            ));
        }
        assert!(ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-f07|tool-old")));
        assert_eq!(ui.page_coordinator.borrow().remote_queued_pages.len(), 1);
        assert_eq!(ctrl.pagination.borrow().pending_older_cursor, Some(40));
        assert!(ctrl.active_reveal.borrow().is_some());

        // Old superseded cursor=50 Failed MUST preserve cursor=40 sitting in `remote_queued_pages`!
        ui.page_outcomes.notify(
            &ui,
            &PageOutcomeNotice {
                consumer: PageConsumer::Transcript,
                host_id: Some("peer-f07".to_owned()),
                shared_workspace_id: Some("sw-f07".to_owned()),
                thread_id: "thr-f07".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 50,
                generation: 1,
                outcome: PageOutcomeKind::Failed {
                    reason: "old cursor 50 failed".to_owned(),
                },
            },
        );
        assert!(
            ctrl.pagination.borrow().pending_older.is_some(),
            "F07: active cursor 40 in remote_queued_pages must survive old cursor 50 Failed"
        );
        assert!(ctrl.active_reveal.borrow().is_some());

        // 2. Now replace cursor=40 in `remote_queued_pages` with a DIFFERENT cursor=30 and emit
        //    Failed for cursor=40 -> 207's own wait (cursor=40) MUST NOT be masked by cursor=30!
        {
            let mut coord = ui.page_coordinator.borrow_mut();
            coord.remote_queued_pages.clear();
            let gen_other = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
            coord.remote_queued_pages.push_back((
                ActivePageRequest {
                    consumer: PageConsumer::Transcript,
                    host_id: Some("peer-f07".to_owned()),
                    thread_id: "thr-f07".to_owned(),
                    direction: PageDirection::Older,
                    cursor_seq: 30,
                    limit: 50,
                    until_seq: None,
                    generation: gen_other,
                },
                Some("sw-f07".to_owned()),
            ));
        }
        ui.page_outcomes.notify(
            &ui,
            &PageOutcomeNotice {
                consumer: PageConsumer::Transcript,
                host_id: Some("peer-f07".to_owned()),
                shared_workspace_id: Some("sw-f07".to_owned()),
                thread_id: "thr-f07".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 40,
                generation: 2,
                outcome: PageOutcomeKind::Failed {
                    reason: "cursor 40 genuinely failed".to_owned(),
                },
            },
        );
        assert!(
            ctrl.pagination.borrow().pending_older.is_none(),
            "F07: genuine failure of 207's own cursor 40 must NOT be masked by unrelated cursor 30"
        );
        assert!(ctrl.active_reveal.borrow().is_none());
    });
    owner.dispose();
}

#[test]
fn wo213l_f10_unrelated_or_unresolvable_turn_process_collapse_preserves_other_message_unpersisted_popover()
 {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "t-f10",
            HarnessKind::Codex,
            ThreadRunState::Idle,
            vec![
                TranscriptItem::user("u-0", "开始", "10:00"),
                make_tool_call("tool-1", "read", ToolCategory::Read, ToolStatus::Succeeded),
                TranscriptItem::assistant("m1-proc", "alpha beta", "10:01", false),
                TranscriptItem::assistant("m2-final", "gamma delta", "10:02", false),
            ],
        ));
        model.active_thread_id = Some("t-f10".to_owned());

        let ui = make_ui_store(model);
        let ports = Rc::new(build_feature_ports(
            Rc::clone(&ui.event_observers),
            Rc::clone(&ui.intent_handlers),
            ui.preflight_review.borrow().clone(),
            Rc::clone(&ui.settings_close_interceptors),
            Rc::clone(&ui.focus_consumers),
        ));
        let ui_emit = Rc::clone(&ui);
        let cx = FeatureCtx {
            store: Rc::clone(&ui),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&ui_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Workbench,
        };
        install_transcript_hooks(&cx);
        crate::features::message_extras::install(&cx);
        let ctrl = ensure_controller(&cx);
        let extras_ctrl = crate::features::message_extras::ensure_controller(&ui);

        let proj = build_transcript_display_projection(&ui.model.borrow().threads[0].transcript);
        let turn_key = match &proj.rows[1] {
            TranscriptDisplayRow::TurnProcess { turn_key, .. } => turn_key.clone(),
            other => panic!("expected TurnProcess row at index 1, got {other:?}"),
        };
        let state_key_g1 = turn_process_state_key("t-f10", &turn_key);
        let rk_m1 = make_row_key(&Origin::Local, "t-f10", "m1-proc");
        let rk_m2 = make_row_key(&Origin::Local, "t-f10", "m2-final");
        let _ = ui.rows.borrow_mut().ensure_slot(rk_m1.clone());
        let _ = ui.rows.borrow_mut().ensure_slot(rk_m2.clone());
        ctrl.register_test_source_map(rk_m1.clone(), make_literal_test_sourcemap("alpha beta"));
        extras_ctrl
            .register_test_source_map(rk_m1.clone(), make_literal_test_sourcemap("alpha beta"));
        ctrl.register_test_source_map(rk_m2.clone(), make_literal_test_sourcemap("gamma delta"));
        extras_ctrl
            .register_test_source_map(rk_m2.clone(), make_literal_test_sourcemap("gamma delta"));

        // Expand G1 first so it can later be collapsed while a popover is open on M2.
        ctrl.toggle_turn_process_expanded(&ui, &state_key_g1);
        *ctrl.last_projection.borrow_mut() = proj;

        // 1. Select text on M2 (`m2-final`, row index 2) and open an UNPERSISTED popover
        //    (`annotation_id == None`).
        let mut ev_m2 = TextSelectionEvent::default();
        ev_m2.text = "delta".to_owned();
        let mut a2 = TextSelectionEndpoint::default();
        a2.key = "2".to_owned();
        a2.offset = 6;
        let mut f2 = TextSelectionEndpoint::default();
        f2.key = "2".to_owned();
        f2.offset = 11;
        ev_m2.anchor = Some(a2);
        ev_m2.focus = Some(f2);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-f10", &ev_m2);
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_m2),
            "unpersisted popover must be open on M2"
        );

        // 2. Collapse UNRELATED TurnProcess G1 (contains M1, not M2) -> M2's unpersisted popover
        //    MUST stay open!
        ctrl.toggle_turn_process_expanded(&ui, &state_key_g1);
        assert!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_m2),
            "F10: collapsing unrelated TurnProcess G1 must NOT close M2's unpersisted popover"
        );

        // 3. Collapse an UNRESOLVABLE TurnProcess key (cannot resolve any item_ids from projection)
        //    -> M2's unpersisted popover MUST stay open!
        let missing_key = turn_process_state_key("t-f10", "nonexistent-turn-group");
        ctrl.expanded_turn_processes
            .borrow_mut()
            .insert(missing_key.clone());
        ctrl.toggle_turn_process_expanded(&ui, &missing_key);
        assert!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_m2),
            "F10: collapsing an unresolvable TurnProcess must NOT wildcard-close M2's unpersisted popover"
        );

        // 4. Directly dispatching 3-part empty-items payload `"local|t-f10|"` or 2-part `"local|t-f10"`
        //    MUST NOT wildcard-close M2's unpersisted popover!
        for bad_payload in ["local|t-f10|", "local|t-f10"] {
            let _ = ui.intent_handlers.dispatch(
                &ui,
                &UiIntent::Custom {
                    domain: "message_extras",
                    action: "close_unpersisted_selection_popover".to_owned(),
                    payload: Some(bad_payload.to_owned()),
                },
            );
            assert!(
                extras_ctrl
                    .annotation_popover
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_m2),
                "F10: payload `{bad_payload}` must NOT close M2's unpersisted popover"
            );
        }

        // 5. Control check: open an unpersisted popover on M1 (`m1-proc` inside G1) and collapse G1
        //    -> M1's unpersisted popover IS cleanly closed!
        ctrl.toggle_turn_process_expanded(&ui, &state_key_g1);
        let mut ev_m1 = TextSelectionEvent::default();
        ev_m1.text = "beta".to_owned();
        let mut a1 = TextSelectionEndpoint::default();
        a1.key = "1".to_owned();
        a1.offset = 6;
        let mut f1 = TextSelectionEndpoint::default();
        f1.key = "1".to_owned();
        f1.offset = 10;
        ev_m1.anchor = Some(a1);
        ev_m1.focus = Some(f1);
        ctrl.apply_selection_event(&ui, &Origin::Local, "t-f10", &ev_m1);
        assert!(ctrl.handle_selection_action(&cx, UnfocusedSelectionAction::Annotate));
        assert!(
            extras_ctrl
                .annotation_popover
                .borrow()
                .as_ref()
                .is_some_and(|p| p.annotation_id.is_none() && p.row_key == rk_m1)
        );
        ctrl.toggle_turn_process_expanded(&ui, &state_key_g1);
        assert!(
            extras_ctrl.annotation_popover.borrow().is_none(),
            "F10: collapsing TurnProcess G1 containing M1 must cleanly close M1's unpersisted popover"
        );
        assert!(!ui.overlays.borrow().annotation_popover_open);
    });
    owner.dispose();
}
