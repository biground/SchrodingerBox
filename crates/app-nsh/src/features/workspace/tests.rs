//! Comprehensive unit tests for WO-211 (`features/workspace/**`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CommandSendError, CoreEvent, SendDisposition, UiCommand};
use workbench_core::layout::{RightPanelTab, WindowChromeMode};
use workbench_core::model::{
    ActiveRemoteThreadState, ApprovalDetail, ApprovalTargetKind, DraftAnnotation, HarnessKind,
    InteractionCard, InteractionPayload, PendingInteractionKind, PendingInteractionRef,
    RemoteHostSidebarState, SequencedTranscriptItem, ThreadRunState, ThreadSummary,
    ThreadWorktreeInfo, TranscriptItem, TranscriptPage, TurnMetrics, UnifiedDiffFile,
    WorkbenchStore, WorkspaceProject, WorktreePolicy,
};
use workbench_core::peer::{
    PeerCapabilities, RemoteCapabilitiesResponse, RemoteDirEntry, RemotePendingInteraction,
    RemoteThreadSummary,
};
use workbench_core::theme::ThemeMode;

use crate::contracts::ports::{
    ACTION_DOMAIN_WORKSPACE, ACTION_INSPECT_APPROVAL, InspectApprovalPayload,
};
use crate::contracts::{
    AuxSlotPort, CardRenderPort, CardTargetContext, DraftMutation, FeatureCtx, FeaturePorts,
    FilesSubTab, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer,
    PaletteCommandRegistry, PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
    PreflightReviewRequest, ReviewSubTab, RightPanelRoute, SessionSubTab, ToastActionIntent,
    UiIntent, WindowScope,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{
    ActivePageRequest, ActiveThreadSignal, PageDirection, PreflightRequestContext,
    SharedInteractionKey, SharedSubmissionState, UiStore, diff_annotations_fingerprint,
};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone, UiPreferences};

use super::diff_preflight::{
    DEFAULT_DIFF_MAX_RENDER_LINES, DiffAnchor, DiffAnchorCheckResult, DiffAnchorVerifier,
    DiffPreflightCoordinator, DiffPreflightExecutionMode, DiffPreflightInFlightGuard,
    DiffPreflightReviewer, GitGroup, GitRow, GitSnapshot, PreflightTrackKey, parse_git_status,
    plan_diff_render_lines, verify_anchor_root_disk_canonical_blocking,
};
use super::files_library::{
    AssetKind, HtmlDetailState, LibraryFilter, LibraryTargetKey, MAX_HTML_SKELETON_READ_BYTES,
    active_library_target_key, collect_session_assets, local_library_target_key_for_thread,
    parse_html_skeleton, partition_library_assets, precheck_html_preview_input_syntax,
    read_html_skeleton_bounded, request_library_older_history,
    resolve_html_preview_with_fingerprint_blocking, validate_html_preview_path,
};
use super::files_tree::{
    REMOTE_FILES_PERMISSION_DENIED_MESSAGE, RemoteFileBrowserState,
    collect_visible_local_tree_rows, render_workspace_tree_subtab,
};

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
use super::review_diff::DiffSectionMode;
use super::review_pending::{
    PendingCompareState, PendingRequest, PendingTarget, collect_pending_requests,
    render_pending_subtab, try_submit_pending_approval, withdraw_pending_queued_approval,
};
use super::session_context::{
    TokenWindowSource, build_session_context, compute_context_token_breakdown,
};
use super::{
    CONTROLLERS, DiffAnnotationCheckInput, GitRefreshGuard, HtmlDetailLoadGuard,
    controller_for_store, install, mount, parse_remote_op_pair, show_workspace_toast,
    verify_anchor_for_git_refresh_blocking,
};

struct RecordingAuxPort {
    btw_calls: Cell<usize>,
    scratchpad_calls: Cell<usize>,
}

impl RecordingAuxPort {
    fn new() -> Self {
        Self {
            btw_calls: Cell::new(0),
            scratchpad_calls: Cell::new(0),
        }
    }
}

impl AuxSlotPort for RecordingAuxPort {
    fn render_btw_panel(&self, _cx: &FeatureCtx) -> AnyElement {
        self.btw_calls.set(self.btw_calls.get() + 1);
        view().test_id("mock-aux-btw").into_element()
    }

    fn render_scratchpad_panel(&self, _cx: &FeatureCtx) -> AnyElement {
        self.scratchpad_calls.set(self.scratchpad_calls.get() + 1);
        view().test_id("mock-aux-scratchpad").into_element()
    }
}

struct RecordingCardPort {
    captured_targets: RefCell<Vec<(CardTargetContext, String)>>,
}

impl RecordingCardPort {
    fn new() -> Self {
        Self {
            captured_targets: RefCell::new(Vec::new()),
        }
    }
}

impl CardRenderPort for RecordingCardPort {
    fn render_interaction_card(
        &self,
        _cx: &FeatureCtx,
        target: &CardTargetContext,
        card: &InteractionCard,
    ) -> AnyElement {
        self.captured_targets
            .borrow_mut()
            .push((target.clone(), card.id.clone()));
        view().test_id("mock-card-rendered").into_element()
    }

    fn render_transcript_card(
        &self,
        _cx: &FeatureCtx,
        _target: &CardTargetContext,
        _item: &TranscriptItem,
    ) -> Option<AnyElement> {
        None
    }
}

fn make_test_ctx(
    model: WorkbenchStore,
    aux: Rc<RecordingAuxPort>,
    cards: Rc<RecordingCardPort>,
) -> (FeatureCtx, Rc<RefCell<Vec<UiIntent>>>) {
    let ui = Rc::new(UiStore::new(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        Some(true),
        false,
        false,
    ));
    let dispatched: Rc<RefCell<Vec<UiIntent>>> = Rc::new(RefCell::new(Vec::new()));
    let dispatched_clone = Rc::clone(&dispatched);
    let ports = Rc::new(FeaturePorts {
        cards,
        message_extras: crate::features::message_extras::message_extras_port(),
        rail: crate::features::message_extras::rail_slot_port(),
        aux,
        settings_extra: crate::features::settings_extra::settings_extra_pages_port(),
        preflight_review: RefCell::new(Rc::clone(&*ui.preflight_review.borrow())),
        palette_commands: Rc::new(PaletteCommandRegistry::new()),
        event_observers: Rc::clone(&ui.event_observers),
        intent_handlers: Rc::clone(&ui.intent_handlers),
        settings_close_interceptors: Rc::clone(&ui.settings_close_interceptors),
        focus_consumers: Rc::clone(&ui.focus_consumers),
    });
    let cx = FeatureCtx {
        store: ui,
        emit: Rc::new(move |intent| {
            dispatched_clone.borrow_mut().push(intent);
        }),
        ports,
        window_scope: WindowScope::Workbench,
    };
    (cx, dispatched)
}

fn make_basic_thread(id: &str, workspace_id: &str, title: &str) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        title: title.to_owned(),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: Some("gpt-5".to_owned()),
        thinking_level: None,
        state: ThreadRunState::Completed,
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

struct StubDiffVerifier {
    results: BTreeMap<String, DiffAnchorCheckResult>,
}

impl StubDiffVerifier {
    fn new(results: BTreeMap<String, DiffAnchorCheckResult>) -> Self {
        Self { results }
    }
}

impl DiffAnchorVerifier for StubDiffVerifier {
    fn verify_anchor(&self, anchor: &DiffAnchor) -> DiffAnchorCheckResult {
        self.results
            .get(&anchor.path)
            .cloned()
            .unwrap_or(DiffAnchorCheckResult::Matched)
    }
}

struct StubMessagePreflightPort {
    calls: Cell<usize>,
}

impl PreflightReviewPort for StubMessagePreflightPort {
    fn review_before_submit(
        &self,
        _ui: &UiStore,
        _request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        self.calls.set(self.calls.get() + 1);
        PreflightReviewOutcome::Ready
    }
}

fn make_test_workspace(id: &str, name: &str, path: &str) -> WorkspaceProject {
    WorkspaceProject {
        id: id.to_owned(),
        name: name.to_owned(),
        path: path.to_owned(),
        short_badge: "WS".to_owned(),
        last_active_label: "刚刚".to_owned(),
        worktree_policy: WorktreePolicy::default(),
        is_unity_project: false,
    }
}

fn make_diff_anchor(thread: &str, path: &str, number: u32, original: &str) -> DiffAnchor {
    DiffAnchor {
        thread: thread.to_owned(),
        root: "D:/repo".to_owned(),
        path: path.to_owned(),
        base: "abcdef1234567890".to_owned(),
        group: GitGroup::Unstaged,
        old: false,
        number,
        original: original.to_owned(),
        stale: false,
    }
}

#[test]
fn permanent_four_tabs_subtabs_aux_delegation_and_install_wiring() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(WorkbenchStore::empty_state(), Rc::clone(&aux), cards);

        install(&cx);

        // Verify palette commands registered.
        let cmds = cx.ports.palette_commands.list();
        assert!(
            cmds.iter()
                .any(|c| c.id == "workspace-211:open_review_pending")
        );
        assert!(
            cmds.iter()
                .any(|c| c.id == "workspace-211:open_files_library")
        );
        assert!(
            cmds.iter()
                .any(|c| c.id == "workspace-211:open_session_context")
        );
        assert!(
            cmds.iter()
                .any(|c| c.id == "workspace-211:toggle_right_panel")
        );

        // Verify F6 consumer returns false BEFORE mount (unmounted).
        assert!(
            !cx.ports
                .focus_consumers
                .focus_region(ShellFocusRegion::RightPanel)
        );

        // Verify custom workspace intent handler dispatches route opens.
        let handled = cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: "workspace-211",
                action: "open_files_tree".to_owned(),
                payload: None,
            },
        );
        assert!(handled);
        assert_eq!(
            dispatched.borrow().last(),
            Some(&UiIntent::OpenRightRoute(RightPanelRoute::Files(
                FilesSubTab::WorkspaceTree
            )))
        );

        // Verify 4 permanent tab route mappings & sub-tab memory.
        let ctl = controller_for_store(&cx.store);
        assert_eq!(RightPanelTab::ALL.len(), 4);
        ctl.remember_review_sub(ReviewSubTab::Diff);
        ctl.remember_files_sub(FilesSubTab::WorkspaceTree);
        ctl.remember_session_sub(SessionSubTab::Background);
        assert_eq!(
            ctl.route_for_tab(RightPanelTab::Review),
            RightPanelRoute::Review(ReviewSubTab::Diff)
        );
        assert_eq!(
            ctl.route_for_tab(RightPanelTab::Files),
            RightPanelRoute::Files(FilesSubTab::WorkspaceTree)
        );
        assert_eq!(
            ctl.route_for_tab(RightPanelTab::Session),
            RightPanelRoute::Session(SessionSubTab::Background)
        );
        assert_eq!(
            ctl.route_for_tab(RightPanelTab::Scratchpad),
            RightPanelRoute::Scratchpad
        );

        // Mount under a nested owner to test F6 mount -> focus true -> dispose -> focus false.
        let (panel_owner, ()) = create_root(|| {
            let _el = mount(cx.clone());
            assert!(
                cx.ports
                    .focus_consumers
                    .focus_region(ShellFocusRegion::RightPanel)
            );

            // Close right panel -> F6 focus must immediately report false.
            cx.store.signals.right_panel_open.set(false);
            assert!(
                !cx.ports
                    .focus_consumers
                    .focus_region(ShellFocusRegion::RightPanel)
            );
            cx.store.signals.right_panel_open.set(true);
            assert!(
                cx.ports
                    .focus_consumers
                    .focus_region(ShellFocusRegion::RightPanel)
            );

            // Verify AuxSlotPort delegation for `Session(Btw)` and `Scratchpad`.
            let _ = cx.ports.aux.render_btw_panel(&cx);
            let _ = cx.ports.aux.render_scratchpad_panel(&cx);
            assert_eq!(aux.btw_calls.get(), 1);
            assert_eq!(aux.scratchpad_calls.get(), 1);
        });
        panel_owner.dispose();
        // After unmount cleanup, F6 focus consumer must return false.
        assert!(
            !cx.ports
                .focus_consumers
                .focus_region(ShellFocusRegion::RightPanel)
        );
    });
    owner.dispose();
}

#[test]
fn library_inspector_pagination_uses_isolated_consumer_and_never_pollutes_main_transcript() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-lib", "ws-1", "资源库会话");
        t.earliest_loaded_seq = Some(15);
        t.transcript.push(TranscriptItem::assistant(
            "m-cur",
            "当前页提到 `src/main.rs`",
            "刚刚",
            false,
        ));
        model.threads.push(t);
        model.active_thread_id = Some("thr-lib".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx_base, dispatched) = make_test_ctx(model, aux, cards);
        *cx_base.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let dispatched_rec = Rc::clone(&dispatched);
        let store_for_emit = Rc::clone(&cx_base.store);
        let cx = FeatureCtx {
            store: Rc::clone(&cx_base.store),
            emit: Rc::new(move |intent| {
                dispatched_rec.borrow_mut().push(intent.clone());
                crate::bridge::dispatch::handle_intent(&store_for_emit, intent);
            }),
            ports: Rc::clone(&cx_base.ports),
            window_scope: cx_base.window_scope,
        };
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // 1. Request older history from Library -> MUST dispatch `PageConsumer::LibraryInspector`.
        assert!(request_library_older_history(&cx, &ctl));
        assert_eq!(
            dispatched.borrow().as_slice(),
            &[UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::LibraryInspector,
                thread_id: "thr-lib".to_owned(),
                before_seq: 15,
                limit: 50,
            }]
        );

        // 2. Simulate reducer routing an isolated page into `transient.library_inspector_page`
        //    and notifying observers with `CoreEvent::OlderTranscriptPageLoaded`.
        let older_page = TranscriptPage {
            thread_id: "thr-lib".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 5,
                item: TranscriptItem::assistant(
                    "m-old",
                    "历史页生成了 `reports/summary.html` 和 `assets/chart.png`",
                    "早些时候",
                    false,
                ),
            }],
            total_items: 20,
            earliest_seq: Some(5),
            latest_seq: Some(5),
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        cx.store.transient.borrow_mut().library_inspector_page = Some(older_page.clone());
        cx.ports
            .event_observers
            .notify(&cx.store, &CoreEvent::OlderTranscriptPageLoaded(older_page));

        // 3. Main transcript MUST remain untouched (still 1 item), while Library assets include
        //    both historical page assets and current page asset.
        assert_eq!(cx.store.model.borrow().threads[0].transcript.len(), 1);
        let pages = ctl.inspector_pages_snapshot();
        assert_eq!(pages.len(), 1);
        assert_eq!(ctl.earliest_inspector_seq("thr-lib"), Some(5));

        let assets = collect_session_assets(&cx.store.model.borrow(), Some("D:/repo"), &pages);
        assert!(
            assets
                .iter()
                .any(|a| a.display_path == "reports/summary.html" && a.kind == AssetKind::Html)
        );
        assert!(
            assets
                .iter()
                .any(|a| a.display_path == "assets/chart.png" && a.kind == AssetKind::Image)
        );
        assert!(assets.iter().any(|a| a.display_path == "src/main.rs"));

        let partitioned = partition_library_assets(&assets, LibraryFilter::All, "");
        assert_eq!(partitioned.media_grid.len(), 1);
        assert!(partitioned.file_list.len() >= 2);
        assert!(partitioned.show_section_headers);

        // 4. HTML skeleton parsing sanity.
        let skel = parse_html_skeleton(
            "<html><head><title>报告 &amp; 汇总</title></head><body><h1>核心指标</h1><p>吞吐正常</p><script>bad()</script></body></html>",
            "fallback.html",
        );
        assert_eq!(skel.title, "报告 & 汇总");
        assert_eq!(skel.headings, vec!["核心指标"]);
        assert!(skel.lines.iter().any(|l| l.contains("吞吐正常")));
        assert!(!skel.lines.iter().any(|l| l.contains("bad()")));
    });
    owner.dispose();
}

#[test]
fn cross_session_pending_constructs_exact_card_target_context_and_supports_compare_swap() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        // Active thread A has no pending cards.
        let active_a = make_basic_thread("thr-active-a", "ws-1", "当前阅读线程 A");
        // Background local thread B has a pending approval card.
        let mut local_b = make_basic_thread("thr-local-b", "ws-1", "后台本地线程 B");
        local_b.pending_interactions.push(PendingInteractionRef {
            id: "int-local-1".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "执行 cargo fmt".to_owned(),
        });
        local_b.transcript.push(TranscriptItem::Interaction {
            item_id: "row-int-1".to_owned(),
            card: InteractionCard {
                id: "int-local-1".to_owned(),
                related_tool_id: None,
                title: "审批命令".to_owned(),
                summary: "执行 cargo fmt".to_owned(),
                payload: InteractionPayload::Approval(ApprovalDetail {
                    target: ApprovalTargetKind::Command,
                    command: Some("cargo fmt".to_owned()),
                    cwd: Some("D:/repo".to_owned()),
                    diff_files: Vec::new(),
                    reason: None,
                }),
                resolution: None,
            },
        });
        model.threads.push(active_a);
        model.threads.push(local_b);
        model.active_thread_id = Some("thr-active-a".to_owned());

        // Remote host peer-1 & peer-2 BOTH have a thread named "shared-tid" (tests host disambiguation!).
        for (host, sw, int_id) in [
            ("peer-1", "sw-alpha", "int-r1"),
            ("peer-2", "sw-beta", "int-r2"),
        ] {
            let mut st = RemoteHostSidebarState::default();
            st.pending_interactions.push(RemotePendingInteraction {
                host_id: host.to_owned(),
                shared_workspace_id: sw.to_owned(),
                thread_id: "shared-tid".to_owned(),
                thread_title: format!("远端任务 {host}"),
                harness: HarnessKind::Codex,
                interaction_id: int_id.to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: format!("远端审批 {host}"),
                updated_at_ms: 100,
            });
            model.remote_host_states.insert(host.to_owned(), st);
        }

        let reqs = collect_pending_requests(&model);
        assert_eq!(reqs.len(), 3);

        let local_req = reqs
            .iter()
            .find(|r| r.key.interaction == "int-local-1")
            .expect("local req");
        assert_eq!(
            local_req.key.to_card_target_context(),
            CardTargetContext::local("thr-local-b")
        );
        assert!(local_req.key.is_live_approval(&model));

        // Corrupting any of the 4 coordinates invalidates `is_live_approval`.
        for idx in 0..4 {
            let mut bad = local_req.key.clone();
            match idx {
                0 => bad.host.push('!'),
                1 => bad.workspace.push('!'),
                2 => bad.thread.push('!'),
                _ => bad.interaction.push('!'),
            }
            assert!(!bad.is_live_approval(&model));
        }

        let r1 = reqs
            .iter()
            .find(|r| r.key.interaction == "int-r1")
            .expect("peer-1 req");
        let r2 = reqs
            .iter()
            .find(|r| r.key.interaction == "int-r2")
            .expect("peer-2 req");
        assert_eq!(
            r1.key.to_card_target_context(),
            CardTargetContext::remote("peer-1", Some("sw-alpha".to_owned()), "shared-tid")
        );
        assert_eq!(
            r2.key.to_card_target_context(),
            CardTargetContext::remote("peer-2", Some("sw-beta".to_owned()), "shared-tid")
        );

        // Mount pending subtab and verify `CardRenderPort::render_interaction_card` receives
        // `thr-local-b` (the card's true owner), NEVER `thr-active-a`!
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, Rc::clone(&cards));
        let ctl = controller_for_store(&cx.store);
        let _el = render_pending_subtab(cx.clone(), ctl);
        let captured = cards.captured_targets.borrow();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].0, CardTargetContext::local("thr-local-b"));
        assert_eq!(captured[0].1, "int-local-1");

        // Compare View pin + swap test.
        let mut cmp = PendingCompareState {
            primary: Some(local_req.clone()),
            pinned_compare: None,
        };
        cmp.pin_compare(r1.clone());
        assert_eq!(
            cmp.pinned_compare.as_ref().map(|r| &r.key.interaction),
            Some(&"int-r1".to_owned())
        );
        assert!(cmp.swap());
        assert_eq!(
            cmp.primary.as_ref().map(|r| &r.key.interaction),
            Some(&"int-r1".to_owned())
        );
        assert_eq!(
            cmp.pinned_compare.as_ref().map(|r| &r.key.interaction),
            Some(&"int-local-1".to_owned())
        );
    });
    owner.dispose();
}

#[test]
fn worktree_git_status_diff_anchor_codec_and_large_diff_folding() {
    // 1. Git porcelain -z parsing across all 4 groups.
    let raw =
        "UU src/conflict.rs\0MM src/both.rs\0M  src/staged.rs\0 M src/unstaged.rs\0?? src/new.rs\0";
    let rows = parse_git_status(raw).expect("valid git status");
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].group, GitGroup::Conflict);
    assert_eq!(rows[0].path, "src/conflict.rs");
    assert!(
        rows.iter()
            .any(|r| r.group == GitGroup::Unstaged && r.path == "src/both.rs")
    );
    assert!(
        rows.iter()
            .any(|r| r.group == GitGroup::Staged && r.path == "src/both.rs")
    );
    assert!(
        rows.iter()
            .any(|r| r.group == GitGroup::Untracked && r.path == "src/new.rs")
    );
    assert!(parse_git_status(" M ../escape.rs\0").is_err());

    // 2. DiffAnchor roundtrip with special characters (`|` and `%`), stale latch, and rebind.
    let mut anchor = DiffAnchor {
        thread: "thr|1%a".to_owned(),
        root: "D:/repo|main".to_owned(),
        path: "src/lib.rs".to_owned(),
        base: "deadbeef01".to_owned(),
        group: GitGroup::Unstaged,
        old: false,
        number: 42,
        original: "let x = 1;".to_owned(),
        stale: false,
    };
    let mut ann = anchor.annotation("diff-1".to_owned(), "请检查溢出".to_owned());
    assert_eq!(DiffAnchor::decode(&ann), Some(anchor.clone()));

    anchor.mark_stale(&mut ann);
    assert!(DiffAnchor::decode(&ann).expect("stale decode").stale);

    let replacement = DiffAnchor {
        original: "let x = 2;".to_owned(),
        stale: false,
        ..anchor.clone()
    };
    replacement.rebind(&mut ann);
    let rebound = DiffAnchor::decode(&ann).expect("rebound decode");
    assert!(!rebound.stale);
    assert_eq!(rebound.original, "let x = 2;");

    // 3. Large diff folding plan (> DEFAULT_DIFF_MAX_RENDER_LINES = 400).
    assert_eq!(DEFAULT_DIFF_MAX_RENDER_LINES, 400);
    let mut raw_diff = String::from("@@ -1,1 +1,520 @@\n");
    for i in 1..=520 {
        raw_diff.push_str(&format!("+line {i}\n"));
    }
    let big_file = UnifiedDiffFile::from_unified_diff("src/big.rs", &raw_diff, true);
    let folded = plan_diff_render_lines(&big_file, Some(DEFAULT_DIFF_MAX_RENDER_LINES));
    assert_eq!(folded.total_lines, 520);
    assert_eq!(folded.visible_lines, DEFAULT_DIFF_MAX_RENDER_LINES);
    assert_eq!(folded.omitted_lines, 520 - DEFAULT_DIFF_MAX_RENDER_LINES);

    let full = plan_diff_render_lines(&big_file, None);
    assert_eq!(full.visible_lines, 520);
    assert_eq!(full.omitted_lines, 0);
}

#[test]
fn preflight_diff_slot_works_when_panel_closed_preserves_sibling_slot_and_rejects_old_version() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-1", "Repo", "D:/repo"));
        model
            .threads
            .push(make_basic_thread("thr-pf", "ws-1", "预检会话"));
        model.active_thread_id = Some("thr-pf".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);

        // Keep right panel CLOSED and NEVER call `mount(cx)`!
        cx.store.signals.right_panel_open.set(false);

        // Register sibling `210` message slot first, then run `211` `install(cx)`.
        let msg_slot = Rc::new(StubMessagePreflightPort {
            calls: Cell::new(0),
        });
        cx.register_preflight_reviewer(
            PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
            Rc::clone(&msg_slot) as Rc<dyn PreflightReviewPort>,
        );
        install(&cx);

        // Both slots must coexist without overwriting each other!
        assert!(
            cx.store
                .composite_preflight_review
                .has_slot(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS)
        );
        assert!(
            cx.store
                .composite_preflight_review
                .has_slot(PREFLIGHT_SLOT_DIFF_ANNOTATIONS)
        );

        // Swap in a deterministic mock verifier coordinator under `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`
        // to test Ready, Loading -> RevalidateNotice, StaleLocked (all IDs), Blocked, and
        // stale-version non-unlocking!
        let mut results = BTreeMap::new();
        results.insert("src/ok.rs".to_owned(), DiffAnchorCheckResult::Matched);
        results.insert(
            "src/stale_a.rs".to_owned(),
            DiffAnchorCheckResult::Stale { current: None },
        );
        results.insert(
            "src/stale_b.rs".to_owned(),
            DiffAnchorCheckResult::Stale {
                current: Some(make_diff_anchor("thr-pf", "src/stale_b.rs", 12, "new")),
            },
        );
        results.insert(
            "src/broken_repo.rs".to_owned(),
            DiffAnchorCheckResult::Blocked {
                reason: "仓库不可读".to_owned(),
            },
        );
        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::new(StubDiffVerifier::new(results)),
            DiffPreflightExecutionMode::Async,
        ));
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));
        cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, reviewer);

        // Listen for `PreflightRevalidateNotice` emitted to `208`.
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let notices_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test-208", move |_ui, notice| {
            notices_cb.borrow_mut().push(notice.clone());
        });

        // Case 1: Async Loading -> finish -> Notice emitted -> Re-check returns Ready.
        let ann_ok = make_diff_anchor("thr-pf", "src/ok.rs", 10, "fn ok()")
            .annotation("diff-ok".to_owned(), "确认这里".to_owned());
        let draft_v1 = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-pf"), ann_ok.clone());
        let req_v1 = PreflightReviewRequest {
            request_id: 101,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v1.version,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![ann_ok.clone()],
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_v1),
            PreflightReviewOutcome::Loading { request_id: 101 }
        );
        assert!(coord.finish_pending_with_verifier(&cx.store, &req_v1));
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 101);
        assert_eq!(
            notices.borrow()[0].source_slot,
            PREFLIGHT_SLOT_DIFF_ANNOTATIONS
        );
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_v1),
            PreflightReviewOutcome::Ready
        );

        // Case 2: Old-version completion MUST NEVER unlock a newer draft!
        // Start async check on draft v2, then mutate draft to v3 before v2 completes.
        let ann_v2 = make_diff_anchor("thr-pf", "src/ok.rs", 11, "let v2 = 2;")
            .annotation("diff-v2".to_owned(), "v2 批注".to_owned());
        let draft_v2 = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-pf"), ann_v2.clone());
        let req_v2 = PreflightReviewRequest {
            request_id: 201,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v2.version,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![ann_ok.clone(), ann_v2.clone()],
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_v2),
            PreflightReviewOutcome::Loading { request_id: 201 }
        );

        // User edits draft to v3 BEFORE req_v2 finishes!
        let draft_v3 = cx
            .store
            .model
            .borrow_mut()
            .set_draft_text(Some("thr-pf"), "新草稿内容 v3".to_owned());
        assert!(draft_v3.version > draft_v2.version);

        // Delayed completion of v2 MUST return false and emit ZERO new notices!
        let prev_notices = notices.borrow().len();
        assert!(!coord.finish_pending_with_verifier(&cx.store, &req_v2));
        assert_eq!(notices.borrow().len(), prev_notices);

        // Re-submitting v3 MUST NOT reuse v2's rejected result -> returns Loading for v3!
        let req_v3 = PreflightReviewRequest {
            request_id: 202,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![ann_ok.clone(), ann_v2],
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_v3),
            PreflightReviewOutcome::Loading { request_id: 202 }
        );

        // Case 3: Multiple stale diff annotations -> StaleLocked carries ALL mismatched IDs.
        coord.set_mode(DiffPreflightExecutionMode::Sync);
        let ann_s1 = make_diff_anchor("thr-pf", "src/stale_a.rs", 3, "old a")
            .annotation("diff-stale-1".to_owned(), "n1".to_owned());
        let ann_s2 = make_diff_anchor("thr-pf", "src/stale_b.rs", 12, "old b")
            .annotation("diff-stale-2".to_owned(), "n2".to_owned());
        let req_stale = PreflightReviewRequest {
            request_id: 301,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version + 1,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![ann_ok.clone(), ann_s1, ann_s2],
        };
        match cx
            .store
            .composite_preflight_review
            .review_before_submit(&cx.store, &req_stale)
        {
            PreflightReviewOutcome::StaleLocked {
                request_id,
                stale_annotation_ids,
                ..
            } => {
                assert_eq!(request_id, 301);
                assert_eq!(
                    stale_annotation_ids,
                    vec!["diff-stale-1".to_owned(), "diff-stale-2".to_owned()]
                );
            }
            other => panic!("expected StaleLocked with both IDs, got {other:?}"),
        }

        // Case 4: Blocked cases (unreadable Git, corrupted anchor, wrong owner thread).
        let ann_blocked = make_diff_anchor("thr-pf", "src/broken_repo.rs", 1, "x")
            .annotation("diff-blk".to_owned(), "n".to_owned());
        let req_blk = PreflightReviewRequest {
            request_id: 401,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version + 2,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![ann_blocked],
        };
        assert!(matches!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_blk),
            PreflightReviewOutcome::Blocked { .. }
        ));

        let corrupt_ann = DraftAnnotation::new(
            "diff-corrupt",
            "workbench-diff-v1|bad|only_two_parts",
            0..1,
            "x",
            "note",
        );
        let req_corrupt = PreflightReviewRequest {
            request_id: 402,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version + 3,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![corrupt_ann],
        };
        assert!(matches!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_corrupt),
            PreflightReviewOutcome::Blocked { .. }
        ));

        let wrong_owner = make_diff_anchor("thr-other", "src/ok.rs", 1, "x")
            .annotation("diff-wrong".to_owned(), "n".to_owned());
        let req_wrong = PreflightReviewRequest {
            request_id: 403,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version + 4,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![wrong_owner],
        };
        assert!(matches!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_wrong),
            PreflightReviewOutcome::Blocked { .. }
        ));

        // Sibling message annotation slot still invoked cleanly when mixed annotations exist.
        let msg_ann = DraftAnnotation::new("msg-1", "item-msg-1", 0..3, "abc", "note");
        let req_mixed = PreflightReviewRequest {
            request_id: 501,
            draft_key: "thr-pf".to_owned(),
            draft_version: draft_v3.version + 5,
            host_id: None,
            thread_id: Some("thr-pf".to_owned()),
            annotations: vec![msg_ann, ann_ok],
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_mixed),
            PreflightReviewOutcome::Ready
        );
        assert_eq!(msg_slot.calls.get(), 1);
    });
    owner.dispose();
}

#[test]
fn remote_file_browser_projection_scope_isolation_permission_denial_and_peer_revocation() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Bind scope to `(peer-1, sw-1)`.
        assert!(
            ctl.remote_files
                .borrow_mut()
                .sync_scope(Some(("peer-1".to_owned(), "sw-1".to_owned())))
        );

        // Event observer applies matching `RemoteWorkspaceDirLoaded` and rejects mismatched scope.
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::RemoteWorkspaceDirLoaded {
                host_id: "peer-1".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                relative_path: String::new(),
                entries: vec![
                    RemoteDirEntry {
                        name: "src".to_owned(),
                        relative_path: "src".to_owned(),
                        is_dir: true,
                        size_bytes: None,
                    },
                    RemoteDirEntry {
                        name: "README.md".to_owned(),
                        relative_path: "README.md".to_owned(),
                        is_dir: false,
                        size_bytes: Some(256),
                    },
                ],
            },
        );
        assert_eq!(ctl.remote_files.borrow().current_entries().len(), 2);

        // Wrong host update must be dropped without polluting `peer-1`.
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::RemoteWorkspaceDirLoaded {
                host_id: "peer-2".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                relative_path: String::new(),
                entries: Vec::new(),
            },
        );
        assert_eq!(ctl.remote_files.borrow().current_entries().len(), 2);

        // File loaded preview projection.
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::RemoteWorkspaceFileLoaded {
                host_id: "peer-1".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                relative_path: "README.md".to_owned(),
                content: "# Remote Repo".to_owned(),
                total_bytes: 13,
                truncated: false,
                is_binary: false,
            },
        );
        assert_eq!(
            ctl.remote_files
                .borrow()
                .preview_file
                .as_ref()
                .map(|f| f.content.as_str()),
            Some("# Remote Repo")
        );

        // 403 permission_denied clears cache and surfaces explicit message.
        let mut rb = RemoteFileBrowserState::default();
        rb.sync_scope(Some(("peer-x".to_owned(), "sw-x".to_owned())));
        assert!(rb.apply_dir_error("peer-x", "sw-x", "403 permission_denied: allow_read_files"));
        assert!(rb.permission_denied);
        assert_eq!(
            rb.dir_error.as_deref(),
            Some(REMOTE_FILES_PERMISSION_DENIED_MESSAGE)
        );

        // Peer revocation evicts cached remote directory & preview immediately via observer.
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::PairedPeerRevocationUpdated {
                host_id: "peer-1".to_owned(),
                revoked: true,
                peers: Vec::new(),
            },
        );
        assert!(ctl.remote_files.borrow().scope.is_none());
        assert!(ctl.remote_files.borrow().loaded_dirs.is_empty());
        assert!(ctl.remote_files.borrow().preview_file.is_none());

        // Local tree row flattening sanity.
        let rows =
            collect_visible_local_tree_rows(&BTreeMap::new(), &BTreeSet::new(), &BTreeSet::new());
        assert!(rows.is_empty());
    });
    owner.dispose();
}

#[test]
fn session_context_reports_unknown_window_honestly_and_isolates_remote_from_local() {
    let mut model = WorkbenchStore::empty_state();
    let local_tid = "thr-local-ctx".to_owned();
    let mut t = make_basic_thread(&local_tid, "ws-1", "本地主线程");
    t.model_id = None;
    t.transcript
        .push(TranscriptItem::user("u1", "检查 @src/app.rs", "刚刚"));
    model.threads.push(t);
    model.active_thread_id = Some(local_tid.clone());
    model.set_thread_worktree(
        local_tid,
        ThreadWorktreeInfo {
            path: "D:/local-wt".to_owned(),
            branch: "feat/local-secret".to_owned(),
            base_ref: Some("main".to_owned()),
        },
    );

    // When model catalog provides a context window, report `ModelCatalog`.
    if model
        .selected_model()
        .and_then(|m| m.context_window_tokens)
        .is_some()
    {
        let bd_catalog = compute_context_token_breakdown(&model, None);
        assert_eq!(bd_catalog.window_source, TokenWindowSource::ModelCatalog);
        assert!(bd_catalog.window_tokens > 0);
    }

    // When neither harness metrics nor model catalog reports a window, report `Unknown`
    // (`window_tokens == 0`, never fabricate 128K).
    for m in &mut model.available_models {
        m.context_window_tokens = None;
    }
    let bd = compute_context_token_breakdown(&model, None);
    assert_eq!(bd.window_source, TokenWindowSource::Unknown);
    assert_eq!(bd.window_tokens, 0);

    // Hiding history records in UI must not change computed token counts.
    let mut hidden = BTreeSet::new();
    hidden.insert("hist:file:src/app.rs".to_owned());
    let bd_hidden = compute_context_token_breakdown(&model, Some(&hidden));
    assert_eq!(bd.total_tokens, bd_hidden.total_tokens);

    // Attach remote thread -> context MUST NOT leak local worktree branch.
    model.active_remote_thread = Some(ActiveRemoteThreadState {
        host_id: "peer-9".to_owned(),
        host_display_name: "Build-Box".to_owned(),
        shared_workspace_id: "sw-build".to_owned(),
        subscription_id: 9,
        summary: RemoteThreadSummary {
            host_id: "peer-9".to_owned(),
            shared_workspace_id: "sw-build".to_owned(),
            thread_id: "rthr-9".to_owned(),
            title: "远端任务".to_owned(),
            harness: HarnessKind::Pi,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Completed,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 100,
            total_transcript_items: 0,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        },
        items_by_seq: BTreeMap::new(),
        thread: make_basic_thread("rthr-9", "sw-build", "远端任务"),
        resync_notice: None,
    });

    let ctx = build_session_context(&model);
    assert!(ctx.is_remote);
    assert_eq!(ctx.branch_label, "远端工作区");
    assert_ne!(ctx.branch_label, "feat/local-secret");
    assert!(ctx.project_subpath.is_none());
}

#[test]
fn static_guard_zero_sub_15px_ui_fonts_and_zero_per_token_row_subscriptions() {
    let sources: [(&str, &str); 9] = [
        ("mod.rs", include_str!("mod.rs")),
        ("shell.rs", include_str!("shell.rs")),
        ("review_pending.rs", include_str!("review_pending.rs")),
        ("review_diff.rs", include_str!("review_diff.rs")),
        ("files_library.rs", include_str!("files_library.rs")),
        ("files_tree.rs", include_str!("files_tree.rs")),
        ("session_context.rs", include_str!("session_context.rs")),
        (
            "session_background.rs",
            include_str!("session_background.rs"),
        ),
        ("diff_preflight.rs", include_str!("diff_preflight.rs")),
    ];

    for (name, src) in sources {
        // 1. No literal `.text_size(px(N))` below 15px anywhere in production workspace code.
        let mut cursor = src;
        while let Some(idx) = cursor.find(".text_size(px(") {
            let after = &cursor[idx + ".text_size(px(".len()..];
            let end = after
                .find(')')
                .expect("closing paren for text_size(px(...))");
            let num_str = after[..end].trim().trim_end_matches('.');
            if let Ok(val) = num_str.parse::<f32>() {
                assert!(
                    val >= 15.0,
                    "{name} contains forbidden UI font size < 15px: .text_size(px({num_str}))"
                );
            }
            cursor = &after[end + 1..];
        }

        // 2. Any `ui_sm_size.max(...)` must clamp to >= 15.0, and `code_size.max(...)` >= 13.0.
        assert!(
            !src.contains("ui_sm_size.max(14")
                && !src.contains("ui_sm_size.max(13")
                && !src.contains("ui_sm_size.max(12"),
            "{name} must never clamp UI font below 15px"
        );
        assert!(
            !src.contains("code_size.max(12") && !src.contains("code_size.max(11"),
            "{name} must never clamp code/diff font below 13px"
        );

        // 3. Zero per-token `RowSlot` / `rows.borrow` subscriptions in workspace panel.
        assert!(
            !src.contains("RowSlot") && !src.contains(".rows.borrow"),
            "{name} must NOT subscribe to per-token RowSlot signals"
        );

        // 4. Zero fabricated local memory telemetry copy (belongs in SettingsSection::Monitor).
        assert!(
            !src.contains("app.exe 私有工作集") && !src.contains("Harness 进程树"),
            "{name} must NOT embed system memory telemetry inside right panel"
        );

        // 5. P1-1: zero bare `.toast.borrow_mut().show(` calls outside `show_workspace_toast` in `mod.rs`.
        let bare_toast_calls = src.matches(".toast.borrow_mut().show(").count();
        let allowed = usize::from(name == "mod.rs");
        assert_eq!(
            bare_toast_calls, allowed,
            "{name} must route all Toasts through show_workspace_toast (found {bare_toast_calls}, allowed {allowed})"
        );

        // 6. P2-12: non-code/non-diff modules must NEVER reference `code_font`.
        if !matches!(
            name,
            "files_tree.rs" | "review_diff.rs" | "review_pending.rs"
        ) {
            assert!(
                !src.contains("code_font"),
                "{name} is a pure UI module and must NOT use code_font (< 15px)"
            );
        }

        // 7. P1-8: `files_library.rs` must never synchronously call `read_to_string` or `cmd.status()`.
        if name == "files_library.rs" {
            assert!(
                !src.contains("read_to_string") && !src.contains("cmd.status()"),
                "files_library.rs must never read unbounded files or block synchronously on cmd.status()"
            );
        }
    }
}

struct MutableStubDiffVerifier {
    results: Mutex<BTreeMap<String, DiffAnchorCheckResult>>,
}

impl MutableStubDiffVerifier {
    fn new(results: BTreeMap<String, DiffAnchorCheckResult>) -> Self {
        Self {
            results: Mutex::new(results),
        }
    }

    fn set(&self, path: &str, result: DiffAnchorCheckResult) {
        self.results
            .lock()
            .expect("lock")
            .insert(path.to_owned(), result);
    }
}

impl DiffAnchorVerifier for MutableStubDiffVerifier {
    fn verify_anchor(&self, anchor: &DiffAnchor) -> DiffAnchorCheckResult {
        self.results
            .lock()
            .expect("lock")
            .get(&anchor.path)
            .cloned()
            .unwrap_or(DiffAnchorCheckResult::Matched)
    }
}

fn make_remote_thread_state(
    host_id: &str,
    sw_id: &str,
    thread_id: &str,
) -> ActiveRemoteThreadState {
    ActiveRemoteThreadState {
        host_id: host_id.to_owned(),
        host_display_name: format!("Host-{host_id}"),
        shared_workspace_id: sw_id.to_owned(),
        subscription_id: 1,
        summary: RemoteThreadSummary {
            host_id: host_id.to_owned(),
            shared_workspace_id: sw_id.to_owned(),
            thread_id: thread_id.to_owned(),
            title: format!("远端会话 {thread_id}"),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Completed,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 100,
            total_transcript_items: 0,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        },
        items_by_seq: BTreeMap::new(),
        thread: make_basic_thread(thread_id, sw_id, "远端会话"),
        resync_notice: None,
    }
}

#[test]
fn toast_helper_publishes_toast_rev_clears_action_and_schedules_expiry() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);

        cx.store
            .signals
            .toast_action
            .set(Some(ToastActionIntent::RetryBackpressuredCommands));
        let scheduled: Rc<RefCell<Vec<(u64, Duration)>>> = Rc::new(RefCell::new(Vec::new()));
        let sched_cb = Rc::clone(&scheduled);
        *cx.store.toast_expiry_hook.borrow_mut() = Some(Rc::new(move |id, dur| {
            sched_cb.borrow_mut().push((id, dur));
        }));

        let prev_rev = cx.store.signals.toast_rev.get_untracked();
        let id = show_workspace_toast(&cx.store, ToastTone::Success, "已复制命令");

        assert_eq!(cx.store.signals.toast_rev.get_untracked(), prev_rev + 1);
        assert!(cx.store.signals.toast_action.get_untracked().is_none());
        assert_eq!(
            scheduled.borrow().as_slice(),
            &[(id, TOAST_DEFAULT_DURATION)]
        );
        assert_eq!(
            cx.store
                .toast
                .borrow()
                .current()
                .map(|t| t.message.as_str()),
            Some("已复制命令")
        );
    });
    owner.dispose();
}

#[test]
fn preflight_ready_cache_invalidates_on_git_epoch_turn_changes_and_ttl_expiry() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-1", "Repo", "D:/repo"));
        model
            .threads
            .push(make_basic_thread("thr-pf-cache", "ws-1", "预检缓存失效"));
        model.active_thread_id = Some("thr-pf-cache".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);
        install(&cx);

        let mut init = BTreeMap::new();
        init.insert("src/hot.rs".to_owned(), DiffAnchorCheckResult::Matched);
        let verifier = Arc::new(MutableStubDiffVerifier::new(init));
        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::clone(&verifier) as Arc<dyn DiffAnchorVerifier>,
            DiffPreflightExecutionMode::Sync,
        ));
        let ui_bumps = Rc::new(Cell::new(0usize));
        let ui_bumps_cb = Rc::clone(&ui_bumps);
        coord.set_on_state_updated(move || ui_bumps_cb.set(ui_bumps_cb.get() + 1));

        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));
        let ann = make_diff_anchor("thr-pf-cache", "src/hot.rs", 7, "let a = 1;")
            .annotation("diff-hot".to_owned(), "检查这里".to_owned());
        let req = PreflightReviewRequest {
            request_id: 1,
            draft_key: "thr-pf-cache".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-pf-cache".to_owned()),
            annotations: vec![ann],
        };

        // Initial check -> Ready & cached.
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::Ready
        );
        assert_eq!(ui_bumps.get(), 1);

        // Disk changes underneath!
        verifier.set(
            "src/hot.rs",
            DiffAnchorCheckResult::Stale {
                current: Some(make_diff_anchor(
                    "thr-pf-cache",
                    "src/hot.rs",
                    7,
                    "let a = 2;",
                )),
            },
        );

        // 1. Advancing git_epoch immediately invalidates cached Ready -> must return StaleLocked!
        coord.bump_git_epoch();
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::StaleLocked { .. }
        ));

        // 2. Restore Matched, re-cache Ready, then expire TTL -> next edit on disk MUST be caught!
        verifier.set("src/hot.rs", DiffAnchorCheckResult::Matched);
        coord.bump_git_epoch();
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::Ready
        );
        verifier.set("src/hot.rs", DiffAnchorCheckResult::Stale { current: None });
        coord.expire_cached_ttl_for_test("thr-pf-cache");
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::StaleLocked { .. }
        ));

        // 3. `CoreEvent::TurnChangesUpdated` bumps controller's preflight git_epoch.
        let ctl = controller_for_store(&cx.store);
        let epoch_before = ctl.preflight.current_git_epoch();
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::TurnChangesUpdated {
                thread_id: "thr-pf-cache".to_owned(),
                changes: Vec::new(),
            },
        );
        assert!(ctl.preflight.current_git_epoch() > epoch_before);
    });
    owner.dispose();
}

#[test]
fn stale_diff_annotation_recheck_latches_mark_stale_preserves_blocked_priority_and_isolates_rebind_by_thread()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-1", "Repo", "D:/repo"));
        model
            .threads
            .push(make_basic_thread("thr-a", "ws-1", "会话 A"));
        model
            .threads
            .push(make_basic_thread("thr-b", "ws-1", "会话 B"));
        model.active_thread_id = Some("thr-a".to_owned());

        let anchor_a = make_diff_anchor("thr-a", "src/a.rs", 10, "old a");
        let ann_a = anchor_a.annotation("diff-1".to_owned(), "检查 A".to_owned());
        let _ = model.upsert_draft_annotation(Some("thr-a"), ann_a);

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // 1. Live recheck latches `mark_stale` via `UiIntent::MutateDraft` AND records rebind
        //    candidate strictly under `("thr-a", "diff-1")` without colliding with `thr-b`!
        let cand_a = make_diff_anchor("thr-a", "src/a.rs", 10, "new a");
        let mut map = BTreeMap::new();
        map.insert(
            "src/a.rs".to_owned(),
            DiffAnchorCheckResult::Stale {
                current: Some(cand_a.clone()),
            },
        );
        let verifier = StubDiffVerifier::new(map);
        assert_eq!(ctl.recheck_diff_annotations_with(&cx, &verifier), 1);
        assert!(ctl.preflight.is_observed_stale("thr-a", "diff-1"));
        assert!(!ctl.preflight.is_observed_stale("thr-b", "diff-1"));
        assert_eq!(
            ctl.preflight.rebind_candidate("thr-a", "diff-1"),
            Some(cand_a)
        );
        assert_eq!(ctl.preflight.rebind_candidate("thr-b", "diff-1"), None);

        let latched = dispatched
            .borrow()
            .iter()
            .find_map(|intent| match intent {
                UiIntent::MutateDraft {
                    target_owner,
                    mutation: DraftMutation::UpsertAnnotation(updated),
                    ..
                } if target_owner.as_deref() == Some("thr-a") => DiffAnchor::decode(updated),
                _ => None,
            })
            .expect("expected MutateDraft UpsertAnnotation with latched stale");
        assert!(latched.stale);

        // P1-3 regression: receiving `CoreEvent::DraftSaved` for `"thr-a"` (e.g. triggered by the
        // `mark_stale` save round-trip or composer auto-save) MUST NOT erase `rebind_candidate`
        // or `observed_stale_ids` so the "重新绑定" button remains visible!
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::DraftSaved {
                draft_key: "thr-a".to_owned(),
                version: 2,
                saved_len: 16,
                applied: true,
            },
        );
        assert!(ctl.preflight.is_observed_stale("thr-a", "diff-1"));
        assert!(ctl.preflight.rebind_candidate("thr-a", "diff-1").is_some());
        assert_eq!(ctl.preflight.rebind_candidate("thr-b", "diff-1"), None);

        // 2. P2-1: Latched stale anchor MUST NOT short-circuit `Blocked` priority on sibling anchor
        //    AND must still populate rebind candidates for latched stale anchors!
        let mut latched_anchor = make_diff_anchor("thr-a", "src/latched.rs", 5, "old");
        let mut latched_ann = latched_anchor.annotation("diff-latched".to_owned(), "n1".to_owned());
        latched_anchor.mark_stale(&mut latched_ann);

        let blocked_ann = make_diff_anchor("thr-a", "src/broken.rs", 1, "x")
            .annotation("diff-broken".to_owned(), "n2".to_owned());
        let mut map2 = BTreeMap::new();
        map2.insert(
            "src/latched.rs".to_owned(),
            DiffAnchorCheckResult::Stale {
                current: Some(make_diff_anchor("thr-a", "src/latched.rs", 5, "fresh")),
            },
        );
        map2.insert(
            "src/broken.rs".to_owned(),
            DiffAnchorCheckResult::Blocked {
                reason: "仓库损坏".to_owned(),
            },
        );
        let verifier2 = StubDiffVerifier::new(map2);
        let req_mixed = PreflightReviewRequest {
            request_id: 901,
            draft_key: "thr-a".to_owned(),
            draft_version: 2,
            host_id: None,
            thread_id: Some("thr-a".to_owned()),
            annotations: vec![latched_ann.clone(), blocked_ann],
        };
        let decoded = DiffPreflightCoordinator::validate_structural(&req_mixed)
            .expect("latched stale must not short-circuit validate_structural");
        assert_eq!(decoded.len(), 2);
        let batch = DiffPreflightCoordinator::evaluate_anchors(&verifier2, 901, &decoded);
        assert!(matches!(
            batch.outcome,
            PreflightReviewOutcome::Blocked { .. }
        ));
        assert_eq!(
            batch
                .rebind_candidates
                .get(&("thr-a".to_owned(), "diff-latched".to_owned()))
                .and_then(Option::as_ref)
                .map(|a| a.original.as_str()),
            Some("fresh")
        );
    });
    owner.dispose();
}

#[test]
fn remote_diff_loading_dispatches_command_respects_capability_and_parses_errors_without_file_scope()
{
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        // Parse helper checks.
        assert_eq!(
            parse_remote_op_pair(
                "LoadRemoteThreadChanges(peer-a/rthr-1)",
                "LoadRemoteThreadChanges("
            ),
            Some(("peer-a".to_owned(), "rthr-1".to_owned()))
        );
        assert_eq!(
            parse_remote_op_pair(
                "LoadRemoteWorkspaceDir(peer-a/sw-1)",
                "LoadRemoteWorkspaceDir("
            ),
            Some(("peer-a".to_owned(), "sw-1".to_owned()))
        );
        assert_eq!(
            parse_remote_op_pair(
                "LoadRemoteThreadChanges(malformed)",
                "LoadRemoteThreadChanges("
            ),
            None
        );

        let mut model = WorkbenchStore::empty_state();
        model.active_remote_thread = Some(make_remote_thread_state("peer-a", "sw-1", "rthr-1"));
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // 1. Permitted remote thread -> dispatches `UiCommand::LoadRemoteThreadChanges` once.
        assert!(ctl.request_remote_thread_changes_if_eligible(&cx));
        assert!(!ctl.request_remote_thread_changes_if_eligible(&cx));
        assert!(dispatched.borrow().iter().any(|intent| matches!(
            intent,
            UiIntent::DispatchCore(cmd) if matches!(
                cmd.as_ref(),
                UiCommand::LoadRemoteThreadChanges { host_id, thread_id, .. }
                    if host_id == "peer-a" && thread_id == "rthr-1"
            )
        )));

        // 2. 403 error on `LoadRemoteThreadChanges(peer-a/rthr-1)` MUST be observed EVEN WHEN
        //    `remote_files.scope` is `None` (WorkspaceTree never opened)!
        assert!(ctl.remote_files.borrow().scope.is_none());
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::Error {
                operation: "LoadRemoteThreadChanges(peer-a/rthr-1)".to_owned(),
                message: "403 permission_denied: allow_read_diff".to_owned(),
            },
        );
        assert_eq!(
            ctl.remote_changes_denied.borrow().as_ref(),
            Some(&("peer-a".to_owned(), "rthr-1".to_owned()))
        );

        // 3. Mismatched host error for `LoadRemoteWorkspaceDir(peer-other/sw-x)` must NOT pollute
        //    active `remote_files` bound to `(peer-a, sw-1)`.
        ctl.remote_files
            .borrow_mut()
            .sync_scope(Some(("peer-a".to_owned(), "sw-1".to_owned())));
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::Error {
                operation: "LoadRemoteWorkspaceDir(peer-other/sw-x)".to_owned(),
                message: "network timeout".to_owned(),
            },
        );
        assert!(ctl.remote_files.borrow().dir_error.is_none());

        // 4. Capability cache with `allow_read_diff = false` immediately marks denied without RPC.
        {
            let mut m = cx.store.model.borrow_mut();
            m.remote_capabilities_cache.insert(
                ("peer-b".to_owned(), "sw-2".to_owned()),
                RemoteCapabilitiesResponse {
                    host_id: "peer-b".to_owned(),
                    shared_workspace_id: Some("sw-2".to_owned()),
                    harnesses: Vec::new(),
                    models_by_harness: BTreeMap::new(),
                    capabilities: PeerCapabilities {
                        allow_read_diff: false,
                        ..Default::default()
                    },
                    features: Vec::new(),
                },
            );
            m.active_remote_thread = Some(make_remote_thread_state("peer-b", "sw-2", "rthr-2"));
        }
        let prev_len = dispatched.borrow().len();
        assert!(!ctl.request_remote_thread_changes_if_eligible(&cx));
        assert_eq!(dispatched.borrow().len(), prev_len);
        assert_eq!(
            ctl.remote_changes_denied.borrow().as_ref(),
            Some(&("peer-b".to_owned(), "rthr-2".to_owned()))
        );
    });
    owner.dispose();
}

#[test]
fn git_snapshot_and_diff_editor_isolate_strictly_across_threads_remote_and_archived() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-a".to_owned(),
            name: "RepoA".to_owned(),
            path: "D:/repo-a".to_owned(),
            short_badge: "A".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model.workspaces.push(WorkspaceProject {
            id: "ws-b".to_owned(),
            name: "RepoB".to_owned(),
            path: "D:/repo-b".to_owned(),
            short_badge: "B".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model
            .threads
            .push(make_basic_thread("thr-a", "ws-a", "线程 A"));
        model
            .threads
            .push(make_basic_thread("thr-b", "ws-b", "线程 B"));
        model.active_thread_id = Some("thr-a".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Seed Git snapshot & editor on thread A.
        let scope_a = ctl.current_git_scope(&cx.store).expect("scope A");
        *ctl.git_snapshot_scope.borrow_mut() = Some(scope_a);
        *ctl.git_snapshot.borrow_mut() = Some(Ok(GitSnapshot {
            root: "D:/repo-a".to_owned(),
            base: "abc1234".to_owned(),
            rows: vec![GitRow {
                group: GitGroup::Unstaged,
                path: "src/a.rs".to_owned(),
                status: 'M',
            }],
            selected_row: None,
            patch: None,
        }));
        *ctl.selected_git_row.borrow_mut() = Some(GitRow {
            group: GitGroup::Unstaged,
            path: "src/a.rs".to_owned(),
            status: 'M',
        });
        ctl.open_diff_editor(make_diff_anchor("thr-a", "src/a.rs", 12, "let x = 1;"));
        ctl.update_diff_editor_note("thr-a", "线程 A 批注".to_owned());

        // Switch active thread to B -> `sync_git_scope` clears A's snapshot & selected row,
        // bumps generation, and `diff_editor_for_thread("thr-b")` is None!
        let gen_before = ctl.git_request_gen.get();
        cx.store.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());
        assert!(ctl.sync_git_scope(&cx.store));
        assert!(ctl.git_request_gen.get() > gen_before);
        assert!(ctl.git_snapshot.borrow().is_none());
        assert!(ctl.selected_git_row.borrow().is_none());
        assert!(ctl.diff_editor_for_thread("thr-b").is_none());

        // Attempting to save thread A's editor while thread B is active MUST be rejected!
        assert!(!ctl.save_diff_editor(&cx, "thr-a"));
        assert!(dispatched.borrow().is_empty());

        // Switching to archived mode on thread A MUST also reject save (both when active_thread_id
        // still points to thr-a and when active_thread_id points to the archived thread)!
        {
            let mut m = cx.store.model.borrow_mut();
            m.active_thread_id = Some("thr-a".to_owned());
            m.viewing_archived_thread = Some(make_basic_thread("thr-arch", "ws-a", "归档会话"));
        }
        assert!(!ctl.save_diff_editor(&cx, "thr-a"));

        // Switching to a remote thread while local active_thread_id is still thr-a MUST also reject!
        {
            let mut m = cx.store.model.borrow_mut();
            m.viewing_archived_thread = None;
            m.active_remote_thread = Some(make_remote_thread_state("peer-a", "sw-a", "rthr-a"));
        }
        assert!(!ctl.save_diff_editor(&cx, "thr-a"));

        // Clearing remote/archived mode and saving on active thread A succeeds cleanly!
        cx.store.model.borrow_mut().active_remote_thread = None;
        assert!(ctl.save_diff_editor(&cx, "thr-a"));
        assert_eq!(dispatched.borrow().len(), 1);
    });
    owner.dispose();
}

#[test]
fn pending_rejection_note_isolates_by_target_approval_omits_note_and_blocks_double_submit() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);
        let ctl = controller_for_store(&cx.store);

        let key_a = PendingTarget {
            remote: false,
            host: "本机".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-a".to_owned(),
            interaction: "int-a".to_owned(),
        };
        let key_b = PendingTarget {
            remote: false,
            host: "本机".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-b".to_owned(),
            interaction: "int-b".to_owned(),
        };
        let req_a = PendingRequest {
            key: key_a.clone(),
            name: "本机 · ws-1".to_owned(),
            title: "会话 A".to_owned(),
            subtitle: "本机 · ws-1".to_owned(),
            summary: "命令 A".to_owned(),
            kind: PendingInteractionKind::Approval,
        };
        let req_b = PendingRequest {
            key: key_b.clone(),
            name: "本机 · ws-1".to_owned(),
            title: "会话 B".to_owned(),
            subtitle: "本机 · ws-1".to_owned(),
            summary: "命令 B".to_owned(),
            kind: PendingInteractionKind::Approval,
        };

        // Draft typed on A must NOT leak to B!
        ctl.select_pending_request(req_a.clone());
        ctl.set_pending_reason_draft_for(key_a.clone(), "拒绝理由 A".to_owned());
        ctl.select_pending_request(req_b.clone());
        assert_eq!(ctl.pending_reason_draft_for(&key_b), "");
        assert_eq!(ctl.take_pending_reason_note_for(&key_b), None);
        assert_eq!(ctl.pending_reason_draft_for(&key_a), "拒绝理由 A");

        // P1-07: Unified shared interaction lock blocks duplicate submission for the SAME key
        // across Pending & 209 cards, allows independent keys concurrently, and does NOT release
        // merely when clicking Back (`clear_selected_pending`).
        assert!(try_submit_pending_approval(&cx, &ctl, &key_b, true));
        assert!(!try_submit_pending_approval(&cx, &ctl, &key_b, false));
        assert!(
            cx.store
                .is_interaction_submitting(&key_b.to_shared_interaction_key())
        );
        // Different interaction `key_a` is independent and allowed concurrently.
        assert!(try_submit_pending_approval(&cx, &ctl, &key_a, false));
        ctl.clear_selected_pending();
        // Still locked until failure or resolution receipt!
        assert!(!try_submit_pending_approval(&cx, &ctl, &key_b, true));
        assert!(cx.store.fail_interaction_submission(
            &key_b.to_shared_interaction_key(),
            "rpc timeout".to_owned(),
        ));
        assert!(try_submit_pending_approval(&cx, &ctl, &key_b, true));

        // Selecting a pinned compare target as primary deduplicates `pinned_compare` (`P2-9`).
        let mut cmp = PendingCompareState {
            primary: Some(req_a.clone()),
            pinned_compare: Some(req_b.clone()),
        };
        cmp.select_primary(req_b.clone());
        assert_eq!(cmp.primary.as_ref().map(|r| &r.key), Some(&key_b));
        assert!(cmp.pinned_compare.is_none());
    });
    owner.dispose();
}

#[test]
fn html_preview_validates_workspace_bounds_bounds_skeleton_read_and_never_caches_failure() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let base = std::env::temp_dir().join(format!("sb-wo211-html-test-{}", std::process::id()));
        let ws = base.join("ws");
        let outside = base.join("outside.html");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&ws).expect("create ws");

        let ok_html = ws.join("report.html");
        let mut big_html = String::from(
            "<html><head><title>测试报告</title></head><body><h1>摘要</h1><p>核心结论</p>",
        );
        big_html.push_str(&"x".repeat(MAX_HTML_SKELETON_READ_BYTES * 2));
        big_html.push_str("</body></html>");
        std::fs::write(&ok_html, &big_html).expect("write ok html");
        std::fs::write(&outside, "<html><title>Secret</title></html>").expect("write outside");

        let ws_str = ws.to_string_lossy().to_string();

        // 1. Path traversal `../outside.html` and outside absolute path MUST be rejected!
        assert!(validate_html_preview_path(Some(&ws_str), "../outside.html", None).is_err());
        assert!(
            validate_html_preview_path(Some(&ws_str), &outside.to_string_lossy(), Some(&outside),)
                .is_err()
        );

        // 2. Valid in-workspace HTML path passes and bounded skeleton reads cleanly.
        let canon = validate_html_preview_path(Some(&ws_str), "report.html", Some(&ok_html))
            .expect("valid workspace html");
        let skel = read_html_skeleton_bounded(&canon, "report.html").expect("bounded skeleton");
        assert_eq!(skel.title, "测试报告");
        assert_eq!(skel.headings, vec!["摘要"]);

        // 3. Opening HTML detail in headless test degrades to skeleton and NEVER caches failure!
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);
        let ctl = controller_for_store(&cx.store);

        assert!(!ctl.open_html_detail(
            &cx,
            "bad".to_owned(),
            "outside.html".to_owned(),
            Some(ws_str.clone()),
            "../outside.html".to_owned(),
            None,
        ));
        assert!(ctl.html_detail_state.borrow().is_none());

        assert!(ctl.open_html_detail(
            &cx,
            "report.html".to_owned(),
            "report.html".to_owned(),
            Some(ws_str),
            "report.html".to_owned(),
            Some(ok_html),
        ));
        let st = ctl
            .html_detail_state
            .borrow()
            .clone()
            .expect("html detail state");
        assert!(!st.loading);
        assert_eq!(
            st.skeleton.as_ref().map(|s| s.title.as_str()),
            Some("测试报告")
        );
        assert!(ctl.html_snapshot_cache.borrow().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    });
    owner.dispose();
}

#[test]
fn remote_root_non_403_error_stops_infinite_retry_until_manual_refresh() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.active_remote_thread = Some(make_remote_thread_state("peer-r", "sw-r", "rthr-r"));
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // First render triggers exactly 1 root dir load.
        let _ = render_workspace_tree_subtab(cx.clone(), Rc::clone(&ctl));
        assert_eq!(dispatched.borrow().len(), 1);

        // Non-403 RPC error arrives (e.g. network timeout).
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::Error {
                operation: "LoadRemoteWorkspaceDir(peer-r/sw-r)".to_owned(),
                message: "rpc timeout".to_owned(),
            },
        );
        assert_eq!(
            ctl.remote_files.borrow().dir_error.as_deref(),
            Some("rpc timeout")
        );

        // Subsequent re-renders MUST NOT retry infinitely!
        let _ = render_workspace_tree_subtab(cx.clone(), Rc::clone(&ctl));
        let _ = render_workspace_tree_subtab(cx.clone(), Rc::clone(&ctl));
        assert_eq!(dispatched.borrow().len(), 1);

        // Manual refresh explicitly clears error and dispatches exactly 1 retry.
        ctl.refresh_remote_dir(&cx, "peer-r".to_owned(), "sw-r".to_owned(), String::new());
        assert_eq!(dispatched.borrow().len(), 2);
    });
    owner.dispose();
}

#[test]
fn first_time_local_file_preview_is_not_wiped_when_workspace_tree_renders() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let ws = std::env::temp_dir().join(format!("sb-wo211-preview-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join("src")).expect("create src");
        std::fs::write(ws.join("src/hello.rs"), "fn main() {}\n").expect("write file");
        let ws_str = ws.to_string_lossy().to_string();

        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-prev".to_owned(),
            name: "PrevRepo".to_owned(),
            path: ws_str,
            short_badge: "PR".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model
            .threads
            .push(make_basic_thread("thr-prev", "ws-prev", "预览会话"));
        model.active_thread_id = Some("thr-prev".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);
        let ctl = controller_for_store(&cx.store);

        // Controller has NEVER opened WorkspaceTree yet (`local_workspace_root == None`).
        assert!(ctl.local_workspace_root.borrow().is_none());

        // Open preview from Library / `preview_artifact`, then render WorkspaceTree!
        ctl.open_local_file_preview(&cx, "src/hello.rs".to_owned());
        assert!(ctl.local_preview.borrow().is_some());

        let _ = render_workspace_tree_subtab(cx.clone(), Rc::clone(&ctl));
        assert_eq!(
            ctl.local_preview
                .borrow()
                .as_ref()
                .map(|d| d.relative_path.as_str()),
            Some("src/hello.rs")
        );

        let _ = std::fs::remove_dir_all(&ws);
    });
    owner.dispose();
}

#[test]
fn controller_registry_evicts_on_owner_dispose_and_history_pagination_is_single_flight() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let before_count = CONTROLLERS.with(|reg| reg.borrow().len());

    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-sf", "ws-1", "单飞分页会话");
        t.earliest_loaded_seq = Some(20);
        t.has_unread_changes = true;
        model.threads.push(t);
        model.active_thread_id = Some("thr-sf".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx_base, dispatched) = make_test_ctx(model, aux, cards);
        *cx_base.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let dispatched_rec = Rc::clone(&dispatched);
        let store_for_emit = Rc::clone(&cx_base.store);
        let cx = FeatureCtx {
            store: Rc::clone(&cx_base.store),
            emit: Rc::new(move |intent| {
                dispatched_rec.borrow_mut().push(intent.clone());
                if matches!(intent, UiIntent::LoadOlderTranscript { .. }) {
                    crate::bridge::dispatch::handle_intent(&store_for_emit, intent);
                }
            }),
            ports: Rc::clone(&cx_base.ports),
            window_scope: cx_base.window_scope,
        };
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Single-flight history pagination: second click while in-flight is ignored.
        assert!(request_library_older_history(&cx, &ctl));
        assert!(!request_library_older_history(&cx, &ctl));
        assert_eq!(dispatched.borrow().len(), 1);

        // Error clears single-flight lock cleanly (after reducer releases the coordinator slot).
        cx.store.page_coordinator.borrow_mut().older_in_flight = None;
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::Error {
                operation: "LoadOlderTranscriptPage".to_owned(),
                message: "db busy".to_owned(),
            },
        );
        assert!(!ctl.is_library_history_loading());
        assert!(request_library_older_history(&cx, &ctl));
        assert_eq!(dispatched.borrow().len(), 2);

        // P2-05: `maybe_mark_changes_read` MUST NOT mutate `model` directly; it dispatches
        // `UiCommand::MarkChangesRead` so `bridge/dispatch.rs` remains the single writer.
        cx.store.signals.right_panel_open.set(true);
        cx.store
            .signals
            .right_panel_route
            .set(RightPanelRoute::Review(ReviewSubTab::Diff));
        cx.store.signals.workbench_window_active.set(true);
        let ws_rev_before = cx.store.signals.workspace_rev.get_untracked();
        let sb_rev_before = cx.store.signals.sidebar_rev.get_untracked();
        assert!(ctl.maybe_mark_changes_read(&cx));
        assert!(cx.store.model.borrow().threads[0].has_unread_changes);
        assert_eq!(
            cx.store.signals.workspace_rev.get_untracked(),
            ws_rev_before
        );
        assert_eq!(cx.store.signals.sidebar_rev.get_untracked(), sb_rev_before);
        assert!(dispatched.borrow().iter().any(|intent| matches!(
            intent,
            UiIntent::DispatchCore(cmd) if matches!(
                cmd.as_ref(),
                UiCommand::MarkChangesRead { thread_id } if thread_id == "thr-sf"
            )
        )));
    });
    owner.dispose();

    // Registry entry MUST have been evicted automatically on `app_owner` disposal (`P2-14`)!
    let after_count = CONTROLLERS.with(|reg| reg.borrow().len());
    assert_eq!(after_count, before_count);
}

#[test]
fn worktree_git_auto_refreshes_on_active_thread_switch_and_remote_diff_reentry_refreshes() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let base = std::env::temp_dir().join(format!("sb-wo211-git-switch-{}", std::process::id()));
    let dir_a = base.join("repo_a");
    let dir_b = base.join("repo_b");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&dir_a).expect("create dir_a");
    std::fs::create_dir_all(&dir_b).expect("create dir_b");
    let dir_a_str = dir_a.to_string_lossy().to_string();
    let dir_b_str = dir_b.to_string_lossy().to_string();

    let (owner, (cx, dispatched, ctl, _el)) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-a".to_owned(),
            name: "RepoA".to_owned(),
            path: dir_a_str.clone(),
            short_badge: "A".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model.workspaces.push(WorkspaceProject {
            id: "ws-b".to_owned(),
            name: "RepoB".to_owned(),
            path: dir_b_str.clone(),
            short_badge: "B".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model
            .threads
            .push(make_basic_thread("thr-a", "ws-a", "线程 A"));
        model
            .threads
            .push(make_basic_thread("thr-b", "ws-b", "线程 B"));
        model.active_thread_id = Some("thr-a".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Open `Review(Diff)` in `WorktreeGit` mode and mount the reactive shell.
        cx.store.signals.right_panel_open.set(true);
        cx.store
            .signals
            .right_panel_route
            .set(RightPanelRoute::Review(ReviewSubTab::Diff));
        cx.store
            .signals
            .active_thread
            .set(ActiveThreadSignal::local("thr-a"));
        ctl.diff_section_mode.set(DiffSectionMode::WorktreeGit);

        let el = mount(cx.clone());
        (cx, dispatched, ctl, el)
    });

    // `create_root` has now dropped `RootGuard` (`end_updates`), so the initial `effect` in
    // `mount_workspace_shell` has flushed and every subsequent signal write flushes immediately.
    assert_eq!(
        ctl.git_snapshot_scope.borrow().as_ref(),
        Some(&("thr-a".to_owned(), dir_a_str))
    );
    assert!(ctl.git_snapshot.borrow().is_some());
    let gen_after_a = ctl.git_request_gen.get();

    // P1-5 regression: switching active thread from A to B while staying in `WorktreeGit`
    // MUST automatically refresh and populate thread B's snapshot instead of getting stuck at None!
    cx.store.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());
    cx.store
        .signals
        .active_thread
        .set(ActiveThreadSignal::local("thr-b"));
    assert!(ctl.git_request_gen.get() > gen_after_a);
    assert_eq!(
        ctl.git_snapshot_scope.borrow().as_ref(),
        Some(&("thr-b".to_owned(), dir_b_str))
    );
    assert!(ctl.git_snapshot.borrow().is_some());
    assert!(ctl.git_refreshing_scope.borrow().is_none());

    // §3-3 regression: leaving `Review(Diff)` and re-entering triggers a fresh remote diff load.
    cx.store.model.borrow_mut().active_remote_thread =
        Some(make_remote_thread_state("peer-re", "sw-re", "rthr-re"));
    cx.store
        .signals
        .active_thread
        .set(ActiveThreadSignal::remote("peer-re", "rthr-re"));
    let count_load_remote = || {
        dispatched
            .borrow()
            .iter()
            .filter(|intent| {
                matches!(
                    intent,
                    UiIntent::DispatchCore(cmd) if matches!(
                        cmd.as_ref(),
                        UiCommand::LoadRemoteThreadChanges { host_id, thread_id, .. }
                            if host_id == "peer-re" && thread_id == "rthr-re"
                    )
                )
            })
            .count()
    };
    assert_eq!(count_load_remote(), 1);

    // Leave Review(Diff) -> re-enter Review(Diff) -> dispatches fresh load (count == 2).
    cx.store
        .signals
        .right_panel_route
        .set(RightPanelRoute::Files(FilesSubTab::Library));
    cx.store
        .signals
        .right_panel_route
        .set(RightPanelRoute::Review(ReviewSubTab::Diff));
    assert_eq!(count_load_remote(), 2);

    owner.dispose();
    let _ = std::fs::remove_dir_all(&base);
}

// ============================================================================
// Wave 2B (`213c`) Closure Regression Tests (P1-01, 06, 07, 08, 09, 10, 12; P2-03, 05, 07, 08)
// ============================================================================

#[test]
fn p1_01_queued_item_async_diff_preflight_succeeds_after_live_draft_cleared_and_isolates_concurrent_tracks()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-1", "Repo", "D:/repo"));
        model
            .threads
            .push(make_basic_thread("thr-q", "ws-1", "队列预检会话"));
        model.active_thread_id = Some("thr-q".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);

        let mut results = BTreeMap::new();
        results.insert("src/queued.rs".to_owned(), DiffAnchorCheckResult::Matched);
        results.insert("src/live.rs".to_owned(), DiffAnchorCheckResult::Matched);
        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::new(StubDiffVerifier::new(results)),
            DiffPreflightExecutionMode::Async,
        ));
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));
        cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, reviewer);

        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let notices_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test-p1-01", move |_ui, notice| {
            notices_cb.borrow_mut().push(notice.clone());
        });

        // 1. User composes a draft with Diff annotation, then enqueues it and live draft clears!
        let ann_q = make_diff_anchor("thr-q", "src/queued.rs", 10, "let queued = 1;")
            .annotation("diff-q1".to_owned(), "队列批注".to_owned());
        let queued_ver = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-q"), ann_q.clone())
            .version;
        let _ = cx
            .store
            .model
            .borrow_mut()
            .clear_draft_if_version_matches(Some("thr-q"), queued_ver);
        assert!(
            cx.store
                .model
                .borrow()
                .draft_annotations_for(Some("thr-q"))
                .is_empty()
        );

        // Register immutable queue-item preflight context in `UiStore`.
        let req_q = PreflightReviewRequest {
            request_id: 7001,
            draft_key: "thr-q".to_owned(),
            draft_version: queued_ver,
            host_id: None,
            thread_id: Some("thr-q".to_owned()),
            annotations: vec![ann_q.clone()],
        };
        cx.store
            .register_preflight_context(PreflightRequestContext {
                request_id: req_q.request_id,
                draft_key: req_q.draft_key.clone(),
                draft_version: req_q.draft_version,
                queue_item_id: Some("queue-item-1".to_owned()),
                annotations_fingerprint: diff_annotations_fingerprint(&req_q.annotations),
            });

        // Cold cache returns `Loading`.
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_q),
            PreflightReviewOutcome::Loading { request_id: 7001 }
        );
        assert!(coord.has_in_flight_for("thr-q", Some("queue-item-1")));

        // 2. While queued item is in flight, user writes a brand-new live draft and starts its
        //    own async check concurrently!
        let ann_live = make_diff_anchor("thr-q", "src/live.rs", 20, "let live = 2;")
            .annotation("diff-live".to_owned(), "实时新草稿".to_owned());
        let live_ver = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-q"), ann_live.clone())
            .version;
        let req_live = PreflightReviewRequest {
            request_id: 7002,
            draft_key: "thr-q".to_owned(),
            draft_version: live_ver,
            host_id: None,
            thread_id: Some("thr-q".to_owned()),
            annotations: vec![ann_live.clone()],
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_live),
            PreflightReviewOutcome::Loading { request_id: 7002 }
        );
        assert!(coord.has_in_flight_for("thr-q", Some("queue-item-1")));
        assert!(coord.has_in_flight_for("thr-q", None));

        // Live draft invalidation MUST NOT wipe the queued item's in-flight track!
        coord.invalidate_draft("thr-q");
        assert!(coord.has_in_flight_for("thr-q", Some("queue-item-1")));
        assert!(!coord.has_in_flight_for("thr-q", None));

        // 3. Queued item completes asynchronously -> MUST cache AND emit `PreflightRevalidateNotice`!
        assert!(coord.finish_pending_with_verifier(&cx.store, &req_q));
        assert!(!coord.has_in_flight_for("thr-q", Some("queue-item-1")));
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 7001);
        assert_eq!(notices.borrow()[0].draft_version, queued_ver);
        assert_eq!(
            notices.borrow()[0].source_slot,
            PREFLIGHT_SLOT_DIFF_ANNOTATIONS
        );

        // 4. Second-pass check from `bridge/dispatch.rs` (with a brand-new `request_id`) MUST hit
        //    the verified cache and return `Ready`!
        let req_bridge_second_pass = PreflightReviewRequest {
            request_id: 7099,
            ..req_q.clone()
        };
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_bridge_second_pass),
            PreflightReviewOutcome::Ready
        );

        // 5. Removing a queued item's `preflight_context` prevents completion from caching or notifying.
        let req_q2 = PreflightReviewRequest {
            request_id: 7100,
            draft_key: "thr-q".to_owned(),
            draft_version: queued_ver + 10,
            host_id: None,
            thread_id: Some("thr-q".to_owned()),
            annotations: vec![ann_q],
        };
        cx.store
            .register_preflight_context(PreflightRequestContext {
                request_id: req_q2.request_id,
                draft_key: req_q2.draft_key.clone(),
                draft_version: req_q2.draft_version,
                queue_item_id: Some("queue-item-removed".to_owned()),
                annotations_fingerprint: diff_annotations_fingerprint(&req_q2.annotations),
            });
        assert_eq!(
            cx.store
                .composite_preflight_review
                .review_before_submit(&cx.store, &req_q2),
            PreflightReviewOutcome::Loading { request_id: 7100 }
        );
        let _ = cx.store.remove_preflight_context(7100);
        assert!(!coord.finish_pending_with_verifier(&cx.store, &req_q2));
        assert_eq!(notices.borrow().len(), 1);
    });
    owner.dispose();
}

#[test]
fn p1_06_watch_inspect_approval_selects_exact_quad_overrides_previous_and_clears_when_expired() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut local_t = make_basic_thread("same-tid", "ws-local", "本地审批会话");
        local_t.pending_interactions.push(PendingInteractionRef {
            id: "same-int".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "本地审批 X".to_owned(),
        });
        model.threads.push(local_t);

        let mut peer_a = RemoteHostSidebarState::default();
        peer_a.pending_interactions.push(RemotePendingInteraction {
            host_id: "peer-a".to_owned(),
            shared_workspace_id: "sw-a".to_owned(),
            thread_id: "same-tid".to_owned(),
            thread_title: "远端 A 审批会话".to_owned(),
            harness: HarnessKind::Codex,
            interaction_id: "same-int".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "远端审批 Y".to_owned(),
            updated_at_ms: 100,
        });
        model.remote_host_states.insert("peer-a".to_owned(), peer_a);

        let mut peer_b = RemoteHostSidebarState::default();
        peer_b.pending_interactions.push(RemotePendingInteraction {
            host_id: "peer-b".to_owned(),
            shared_workspace_id: "sw-b".to_owned(),
            thread_id: "same-tid".to_owned(),
            thread_title: "远端 B 审批会话".to_owned(),
            harness: HarnessKind::Codex,
            interaction_id: "same-int".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "远端审批 Z".to_owned(),
            updated_at_ms: 101,
        });
        model.remote_host_states.insert("peer-b".to_owned(), peer_b);

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Pre-select local approval X as primary.
        let reqs = collect_pending_requests(&cx.store.model.borrow());
        let local_x = reqs
            .iter()
            .find(|r| !r.key.remote)
            .expect("local X")
            .clone();
        ctl.select_pending_request(local_x);
        assert_eq!(
            ctl.pending_compare
                .borrow()
                .primary
                .as_ref()
                .map(|r| r.summary.as_str()),
            Some("本地审批 X")
        );

        // 1. Canonical `workspace / inspect_approval` JSON payload switches primary to remote peer-a Y!
        let payload_y = InspectApprovalPayload {
            host_id: Some("peer-a".to_owned()),
            shared_workspace_id: Some("sw-a".to_owned()),
            thread_id: "same-tid".to_owned(),
            interaction_id: "same-int".to_owned(),
        };
        assert!(cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: ACTION_DOMAIN_WORKSPACE,
                action: ACTION_INSPECT_APPROVAL.to_owned(),
                payload: payload_y.encode(),
            },
        ));
        let selected_y = ctl
            .pending_compare
            .borrow()
            .primary
            .clone()
            .expect("selected Y");
        assert!(selected_y.key.remote);
        assert_eq!(selected_y.key.host, "peer-a");
        assert_eq!(selected_y.summary, "远端审批 Y");

        // 2. Legacy `cards / inspect_approval` pipe-delimited payload switches primary to peer-b Z!
        assert!(cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: "cards",
                action: "inspect_approval".to_owned(),
                payload: Some("peer-b|sw-b|same-tid|same-int".to_owned()),
            },
        ));
        let selected_z = ctl
            .pending_compare
            .borrow()
            .primary
            .clone()
            .expect("selected Z");
        assert!(selected_z.key.remote);
        assert_eq!(selected_z.key.host, "peer-b");
        assert_eq!(selected_z.summary, "远端审批 Z");

        // 3. Selecting local `same-tid / same-int` with `host_id: None` matches local X precisely!
        let payload_local = InspectApprovalPayload {
            host_id: None,
            shared_workspace_id: Some("ws-local".to_owned()),
            thread_id: "same-tid".to_owned(),
            interaction_id: "same-int".to_owned(),
        };
        assert!(cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: ACTION_DOMAIN_WORKSPACE,
                action: ACTION_INSPECT_APPROVAL.to_owned(),
                payload: payload_local.encode(),
            },
        ));
        assert_eq!(
            ctl.pending_compare
                .borrow()
                .primary
                .as_ref()
                .map(|r| (r.key.remote, r.summary.as_str())),
            Some((false, "本地审批 X"))
        );

        // 4. Resolved / missing target MUST clear stale primary and emit warning Toast!
        let payload_missing = InspectApprovalPayload {
            host_id: Some("peer-a".to_owned()),
            shared_workspace_id: Some("sw-a".to_owned()),
            thread_id: "same-tid".to_owned(),
            interaction_id: "already-resolved".to_owned(),
        };
        assert!(cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: ACTION_DOMAIN_WORKSPACE,
                action: ACTION_INSPECT_APPROVAL.to_owned(),
                payload: payload_missing.encode(),
            },
        ));
        assert!(ctl.pending_compare.borrow().primary.is_none());
        assert_eq!(
            cx.store
                .toast
                .borrow()
                .current()
                .map(|t| t.message.as_str()),
            Some("该审批已处理或已失效")
        );
    });
    owner.dispose();
}

#[test]
fn p1_07_shared_approval_lock_coordinates_209_and_211_without_cross_interaction_blocking() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let key_1 = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-1".to_owned(),
            interaction: "int-1".to_owned(),
        };
        let key_2 = PendingTarget {
            remote: true,
            host: "peer-1".to_owned(),
            workspace: "sw-1".to_owned(),
            thread: "thr-1".to_owned(),
            interaction: "int-1".to_owned(),
        };

        // 1. Simulate `209` card acquiring the shared lock first -> `211` Pending rejects duplicate!
        assert!(
            cx.store
                .begin_interaction_submission(key_1.to_shared_interaction_key())
        );
        assert!(!try_submit_pending_approval(&cx, &ctl, &key_1, false));
        assert!(dispatched.borrow().is_empty());

        // 2. Different interaction (remote `key_2` with same thread/interaction ID) is NOT blocked!
        assert!(try_submit_pending_approval(&cx, &ctl, &key_2, true));
        assert_eq!(dispatched.borrow().len(), 1);
        assert_eq!(
            cx.store
                .interaction_submission_state(&key_2.to_shared_interaction_key()),
            Some(SharedSubmissionState::InFlight)
        );
        // Second submit on `key_2` is blocked while in-flight.
        assert!(!try_submit_pending_approval(&cx, &ctl, &key_2, false));
        assert_eq!(dispatched.borrow().len(), 1);

        // 3. Failure unlocks retry on `key_1`.
        assert!(cx.store.fail_interaction_submission(
            &key_1.to_shared_interaction_key(),
            "transport disconnected".to_owned(),
        ));
        assert!(try_submit_pending_approval(&cx, &ctl, &key_1, true));
        assert_eq!(dispatched.borrow().len(), 2);
        assert_eq!(
            cx.store
                .interaction_submission_state(&SharedInteractionKey {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-1".to_owned(),
                    interaction_id: "int-1".to_owned(),
                }),
            Some(SharedSubmissionState::InFlight)
        );
    });
    owner.dispose();
}

#[test]
fn p1_08_stable_owner_and_drop_guards_clear_git_html_and_preflight_waiting_states() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-1", "Repo", "D:/repo"));
        model
            .threads
            .push(make_basic_thread("thr-guard", "ws-1", "守卫测试会话"));
        model.active_thread_id = Some("thr-guard".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Stable Owner must be bound automatically.
        assert!(ctl.task_owner.borrow().is_some());

        // 1. Dropping `GitRefreshGuard` clears `git_refreshing_scope` and bumps `local_rev`.
        let rev_before = ctl.local_rev.get_untracked();
        let req_gen = ctl.git_request_gen.get().saturating_add(1);
        ctl.git_request_gen.set(req_gen);
        *ctl.git_refreshing_scope.borrow_mut() =
            Some(("thr-guard".to_owned(), "D:/repo".to_owned()));
        {
            let _guard = GitRefreshGuard::new(Rc::clone(&ctl), req_gen);
        }
        assert!(ctl.git_refreshing_scope.borrow().is_none());
        assert!(ctl.local_rev.get_untracked() > rev_before);

        // 2. Dropping `HtmlDetailLoadGuard` clears `loading` and surfaces interrupt message.
        let detail_gen = ctl.html_detail_gen.get().saturating_add(1);
        ctl.html_detail_gen.set(detail_gen);
        *ctl.html_detail_state.borrow_mut() = Some(HtmlDetailState {
            key: "report.html".to_owned(),
            display_name: "report.html".to_owned(),
            workspace_root: Some("D:/repo".to_owned()),
            display_path: "report.html".to_owned(),
            raw_resolved_path: None,
            resolved_path: None,
            loading: true,
            skeleton: None,
            snapshot_path: None,
            error: None,
            generation: detail_gen,
        });
        let rev_before_html = ctl.local_rev.get_untracked();
        {
            let _guard = HtmlDetailLoadGuard::new(Rc::clone(&ctl), detail_gen);
        }
        let html_st = ctl.html_detail_state.borrow().clone().expect("html state");
        assert!(!html_st.loading);
        assert!(html_st.error.is_some());
        assert!(ctl.local_rev.get_untracked() > rev_before_html);

        // 3. Dropping `DiffPreflightInFlightGuard` clears `in_flight` AND notifies `208` so it
        //    never stalls in `Loading`!
        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::new(StubDiffVerifier::new(BTreeMap::new())),
            DiffPreflightExecutionMode::Async,
        ));
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));
        let ann = make_diff_anchor("thr-guard", "src/x.rs", 1, "let x = 1;")
            .annotation("diff-g1".to_owned(), "note".to_owned());
        let ver = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-guard"), ann.clone())
            .version;
        let req = PreflightReviewRequest {
            request_id: 9001,
            draft_key: "thr-guard".to_owned(),
            draft_version: ver,
            host_id: None,
            thread_id: Some("thr-guard".to_owned()),
            annotations: vec![ann.clone()],
        };
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let notices_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test-p1-08", move |_ui, n| {
            notices_cb.borrow_mut().push(n.clone());
        });
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::Loading { request_id: 9001 }
        );
        assert!(coord.has_in_flight("thr-guard"));
        {
            let _guard = DiffPreflightInFlightGuard::new(
                Rc::clone(&coord),
                PreflightTrackKey::live("thr-guard"),
                9001,
                ver,
                coord.current_git_epoch(),
                DiffPreflightCoordinator::annotations_fingerprint(&req.annotations),
                Rc::downgrade(&cx.store),
            );
        }
        assert!(!coord.has_in_flight("thr-guard"));
        assert_eq!(notices.borrow().len(), 1);
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &req),
            PreflightReviewOutcome::Blocked { .. }
        ));
    });
    owner.dispose();
}

#[test]
fn p1_09_git_recheck_writeback_preserves_note_edits_and_never_resurrects_deleted_rebound_or_cleared()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .threads
            .push(make_basic_thread("thr-wb", "ws-1", "回写保护会话"));
        model.active_thread_id = Some("thr-wb".to_owned());

        let anchor_note = make_diff_anchor("thr-wb", "src/note.rs", 10, "old note line");
        let ann_note = anchor_note.annotation("ann-note".to_owned(), "旧备注".to_owned());

        let anchor_del = make_diff_anchor("thr-wb", "src/del.rs", 20, "old del line");
        let ann_del = anchor_del.annotation("ann-del".to_owned(), "待删除".to_owned());

        let anchor_rebind = make_diff_anchor("thr-wb", "src/rebind.rs", 30, "old rebind line");
        let ann_rebind = anchor_rebind.annotation("ann-rebind".to_owned(), "待重绑".to_owned());

        let _ = model.upsert_draft_annotation(Some("thr-wb"), ann_note.clone());
        let _ = model.upsert_draft_annotation(Some("thr-wb"), ann_del.clone());
        let started_ver = model
            .upsert_draft_annotation(Some("thr-wb"), ann_rebind.clone())
            .version;

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Capture inputs BEFORE concurrent user edits happen during background Git refresh.
        let inputs = vec![
            (
                DiffAnnotationCheckInput::from_annotation(&ann_note, anchor_note),
                DiffAnchorCheckResult::Stale { current: None },
            ),
            (
                DiffAnnotationCheckInput::from_annotation(&ann_del, anchor_del),
                DiffAnchorCheckResult::Stale { current: None },
            ),
            (
                DiffAnnotationCheckInput::from_annotation(&ann_rebind, anchor_rebind),
                DiffAnchorCheckResult::Stale { current: None },
            ),
        ];

        // Concurrent user edits:
        // 1) Edit note on `ann-note` (anchor unchanged);
        let mut edited_note_ann = ann_note;
        edited_note_ann.note = "用户最新备注".to_owned();
        let _ = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-wb"), edited_note_ann);
        // 2) Delete `ann-del`;
        let _ = cx
            .store
            .model
            .borrow_mut()
            .remove_draft_annotation(Some("thr-wb"), "ann-del");
        // 3) Rebind `ann-rebind` to a newer anchor line!
        let new_rebind_anchor = make_diff_anchor("thr-wb", "src/rebind.rs", 35, "new rebind line");
        let latest_ver = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(
                Some("thr-wb"),
                new_rebind_anchor.annotation("ann-rebind".to_owned(), "重绑后备注".to_owned()),
            )
            .version;

        // Background stale results arrive -> ONLY `ann-note` gets latched stale, preserving
        // `"用户最新备注"` AND carrying `expected_version: Some(latest_ver)`!
        // `ann-del` MUST NOT be resurrected, `ann-rebind` MUST NOT be overwritten!
        let stale_count = ctl.apply_diff_annotation_checks(&cx, "thr-wb", started_ver, inputs);
        assert_eq!(stale_count, 1);
        assert_eq!(dispatched.borrow().len(), 1);
        match &dispatched.borrow()[0] {
            UiIntent::MutateDraft {
                target_owner,
                expected_version,
                mutation: DraftMutation::UpsertAnnotation(updated),
            } => {
                assert_eq!(target_owner.as_deref(), Some("thr-wb"));
                assert_eq!(*expected_version, Some(latest_ver));
                assert_eq!(updated.id, "ann-note");
                assert_eq!(updated.note, "用户最新备注");
                assert!(DiffAnchor::decode(updated).expect("decode").stale);
            }
            other => panic!("unexpected intent: {other:?}"),
        }

        // 4) Clear draft on enqueue -> stale writeback MUST emit ZERO intents!
        dispatched.borrow_mut().clear();
        let _ = cx
            .store
            .model
            .borrow_mut()
            .clear_draft_if_version_matches(Some("thr-wb"), latest_ver);
        let cleared_anchor = make_diff_anchor("thr-wb", "src/note.rs", 10, "old note line");
        let cleared_ann = cleared_anchor.annotation("ann-note".to_owned(), "旧".to_owned());
        let stale_after_clear = ctl.apply_diff_annotation_checks(
            &cx,
            "thr-wb",
            latest_ver,
            vec![(
                DiffAnnotationCheckInput::from_annotation(&cleared_ann, cleared_anchor),
                DiffAnchorCheckResult::Stale { current: None },
            )],
        );
        assert_eq!(stale_after_clear, 0);
        assert!(dispatched.borrow().is_empty());
    });
    owner.dispose();
}

#[test]
fn p1_10_and_p2_03_library_isolates_same_id_local_remote_and_main_stream_pagination_never_clears_loading()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-local".to_owned(),
            name: "LocalRepo".to_owned(),
            path: "D:/local-repo".to_owned(),
            short_badge: "LR".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        let mut local_t = make_basic_thread("shared-tid", "ws-local", "本地同名会话");
        local_t.earliest_loaded_seq = Some(20);
        model.threads.push(local_t);
        model.active_thread_id = Some("shared-tid".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx_base, _) = make_test_ctx(model, aux, cards);
        *cx_base.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let store_for_emit = Rc::clone(&cx_base.store);
        let cx = FeatureCtx {
            store: Rc::clone(&cx_base.store),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&store_for_emit, intent);
            }),
            ports: Rc::clone(&cx_base.ports),
            window_scope: cx_base.window_scope,
        };
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let local_key =
            active_library_target_key(&cx.store.model.borrow()).expect("local library key");
        assert!(!local_key.is_remote);

        // 1. Start LibraryInspector pagination, then simulate a MAIN-STREAM `PageConsumer::Transcript`
        //    page arriving (`library_inspector_page == None`) -> MUST NOT clear Library loading!
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading_for(&local_key));
        let main_stream_page = TranscriptPage {
            thread_id: "shared-tid".to_owned(),
            items: Vec::new(),
            total_items: 20,
            earliest_seq: Some(15),
            latest_seq: Some(19),
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::OlderTranscriptPageLoaded(main_stream_page),
        );
        assert!(ctl.is_library_history_loading_for(&local_key));

        // Main-stream pagination error while LibraryInspector still has queued work MUST NOT clear!
        cx.store
            .page_coordinator
            .borrow_mut()
            .queued_older_inspector = Some(ActivePageRequest {
            consumer: PageConsumer::LibraryInspector,
            host_id: None,
            thread_id: "shared-tid".to_owned(),
            direction: PageDirection::Older,
            cursor_seq: 20,
            limit: 50,
            until_seq: None,
            generation: 1,
        });
        cx.ports.event_observers.notify(
            &cx.store,
            &CoreEvent::Error {
                operation: "LoadOlderTranscriptPage".to_owned(),
                message: "main stream failed".to_owned(),
            },
        );
        assert!(ctl.is_library_history_loading_for(&local_key));
        cx.store
            .page_coordinator
            .borrow_mut()
            .queued_older_inspector = None;

        // Now deliver an actual `LibraryInspector` page -> clears loading and indexes under `local_key`.
        let insp_page = TranscriptPage {
            thread_id: "shared-tid".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 5,
                item: TranscriptItem::assistant(
                    "m-local-secret",
                    "本地历史生成了 `reports/local_only.html`",
                    "早些时候",
                    false,
                ),
            }],
            total_items: 20,
            earliest_seq: Some(5),
            latest_seq: Some(5),
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        cx.store.transient.borrow_mut().library_inspector_page = Some(insp_page.clone());
        cx.ports
            .event_observers
            .notify(&cx.store, &CoreEvent::OlderTranscriptPageLoaded(insp_page));
        assert!(!ctl.is_library_history_loading());
        assert_eq!(ctl.inspector_pages_for(&local_key).len(), 1);

        // Seed an open HTML detail for local `shared-tid`.
        *ctl.html_detail_target_scope.borrow_mut() = Some(local_key.clone());
        *ctl.html_detail_state.borrow_mut() = Some(HtmlDetailState {
            key: "reports/local_only.html".to_owned(),
            display_name: "local_only.html".to_owned(),
            workspace_root: Some("D:/local-repo".to_owned()),
            display_path: "reports/local_only.html".to_owned(),
            raw_resolved_path: None,
            resolved_path: None,
            loading: false,
            skeleton: None,
            snapshot_path: None,
            error: None,
            generation: 1,
        });

        // 2. Switch to REMOTE thread with the EXACT SAME `thread_id == "shared-tid"`!
        cx.store.model.borrow_mut().active_remote_thread =
            Some(make_remote_thread_state("peer-1", "sw-1", "shared-tid"));
        let remote_key =
            active_library_target_key(&cx.store.model.borrow()).expect("remote library key");
        assert!(remote_key.is_remote);
        assert_ne!(remote_key, local_key);

        // Remote target MUST have zero inspector pages and `collect_session_assets` MUST NOT scan
        // local inspector pages even if passed in!
        assert!(ctl.inspector_pages_for(&remote_key).is_empty());
        let local_pages = ctl.inspector_pages_for(&local_key);
        let remote_assets = collect_session_assets(&cx.store.model.borrow(), None, &local_pages);
        assert!(
            !remote_assets
                .iter()
                .any(|a| a.display_path.contains("local_only.html"))
        );

        // `sync_on_active_thread_change` MUST clear local HTML detail upon switching to remote same-ID!
        ctl.sync_on_active_thread_change(&cx);
        assert!(ctl.html_detail_state.borrow().is_none());
        assert!(ctl.html_detail_target_scope.borrow().is_none());

        // Switching to a second remote host with same `thread_id` produces a distinct `LibraryTargetKey`.
        cx.store.model.borrow_mut().active_remote_thread =
            Some(make_remote_thread_state("peer-2", "sw-2", "shared-tid"));
        let remote_key_2 =
            active_library_target_key(&cx.store.model.borrow()).expect("remote key 2");
        assert_ne!(remote_key, remote_key_2);
        assert_eq!(
            remote_key_2,
            LibraryTargetKey {
                is_remote: true,
                host_id: Some("peer-2".to_owned()),
                workspace_scope: "sw-2".to_owned(),
                thread_id: "shared-tid".to_owned(),
            }
        );
    });
    owner.dispose();
}

#[test]
fn p1_12_all_eight_workspace_palette_commands_and_both_file_preview_actions_execute() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let ws = std::env::temp_dir().join(format!("sb-wo213c-cmd-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join("src")).expect("create src");
        std::fs::write(ws.join("src/demo.rs"), "pub fn demo() {}\n").expect("write demo");
        let ws_str = ws.to_string_lossy().to_string();

        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-cmd".to_owned(),
            name: "CmdRepo".to_owned(),
            path: ws_str,
            short_badge: "CR".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        model
            .threads
            .push(make_basic_thread("thr-cmd", "ws-cmd", "命令测试会话"));
        model.active_thread_id = Some("thr-cmd".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let route_commands = [
            (
                "workspace-211:open_review_pending",
                RightPanelRoute::Review(ReviewSubTab::Pending),
            ),
            (
                "workspace-211:open_review_diff",
                RightPanelRoute::Review(ReviewSubTab::Diff),
            ),
            (
                "workspace-211:open_review_git",
                RightPanelRoute::Review(ReviewSubTab::Diff),
            ),
            (
                "workspace-211:open_files_library",
                RightPanelRoute::Files(FilesSubTab::Library),
            ),
            (
                "workspace-211:open_files_tree",
                RightPanelRoute::Files(FilesSubTab::WorkspaceTree),
            ),
            (
                "workspace-211:open_session_context",
                RightPanelRoute::Session(SessionSubTab::Context),
            ),
            (
                "workspace-211:open_session_background",
                RightPanelRoute::Session(SessionSubTab::Background),
            ),
        ];

        for (cmd_id, expected_route) in route_commands {
            assert!(
                cx.ports.palette_commands.has_handler(cmd_id),
                "missing executable handler for {cmd_id}"
            );
            dispatched.borrow_mut().clear();
            assert!(cx.ports.palette_commands.execute(&cx, cmd_id));
            assert_eq!(
                dispatched.borrow().last(),
                Some(&UiIntent::OpenRightRoute(expected_route))
            );
            if cmd_id == "workspace-211:open_review_git" {
                assert_eq!(
                    ctl.diff_section_mode.get_untracked(),
                    DiffSectionMode::WorktreeGit
                );
            }
        }

        // 8th command: `toggle_right_panel` closes when open and opens when closed.
        assert!(
            cx.ports
                .palette_commands
                .has_handler("workspace-211:toggle_right_panel")
        );
        cx.store.signals.right_panel_open.set(true);
        dispatched.borrow_mut().clear();
        assert!(
            cx.ports
                .palette_commands
                .execute(&cx, "workspace-211:toggle_right_panel")
        );
        assert_eq!(dispatched.borrow().last(), Some(&UiIntent::CloseRightPanel));

        // Compatibility fallback via `domain == "palette"` + `workspace-211:*`.
        cx.store.signals.right_panel_open.set(false);
        dispatched.borrow_mut().clear();
        assert!(cx.ports.intent_handlers.dispatch(
            &cx.store,
            &UiIntent::Custom {
                domain: "palette",
                action: "workspace-211:open_files_tree".to_owned(),
                payload: Some("右栏工作区".to_owned()),
            },
        ));
        assert_eq!(
            dispatched.borrow().last(),
            Some(&UiIntent::OpenRightRoute(RightPanelRoute::Files(
                FilesSubTab::WorkspaceTree
            )))
        );

        // Both `open_file_preview` AND `preview_artifact` select & open file preview!
        for action in ["open_file_preview", "preview_artifact"] {
            ctl.close_local_preview();
            dispatched.borrow_mut().clear();
            assert!(cx.ports.intent_handlers.dispatch(
                &cx.store,
                &UiIntent::Custom {
                    domain: ACTION_DOMAIN_WORKSPACE,
                    action: action.to_owned(),
                    payload: Some("src/demo.rs".to_owned()),
                },
            ));
            assert_eq!(
                ctl.local_preview
                    .borrow()
                    .as_ref()
                    .map(|d| d.relative_path.as_str()),
                Some("src/demo.rs")
            );
            assert_eq!(
                dispatched.borrow().last(),
                Some(&UiIntent::OpenRightRoute(RightPanelRoute::Files(
                    FilesSubTab::WorkspaceTree
                )))
            );
        }

        let _ = std::fs::remove_dir_all(&ws);
    });
    owner.dispose();
}

#[test]
fn p2_05_p2_07_and_p2_08_single_writer_mark_read_html_precheck_trusted_root_and_epoch_race() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        // 1. P2-07 pure lexical precheck rejects empty / traversal without touching disk.
        assert!(precheck_html_preview_input_syntax(Some("D:/ws"), "../escape.html", None).is_err());
        assert!(precheck_html_preview_input_syntax(None, "rel.html", None).is_err());
        assert!(precheck_html_preview_input_syntax(Some("D:/ws"), "reports/a.html", None).is_ok());

        let base = std::env::temp_dir().join(format!("sb-wo213c-p2-test-{}", std::process::id()));
        let ws_cur = base.join("ws-current");
        let ws_old = base.join("ws-old");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&ws_cur).expect("create ws_cur");
        std::fs::create_dir_all(&ws_old).expect("create ws_old");
        let html_file = ws_cur.join("idx.html");
        std::fs::write(&html_file, "<html><title>OK</title></html>").expect("write html");
        let ws_cur_str = ws_cur.to_string_lossy().to_string();
        let ws_old_str = ws_old.to_string_lossy().to_string();

        let (canon, fp) =
            resolve_html_preview_with_fingerprint_blocking(Some(&ws_cur_str), "idx.html", None)
                .expect("blocking html resolve");
        assert!(canon.is_file());
        assert!(fp.is_some());

        // 2. P2-08 trusted workspace root check rejects old-root anchor, allows current-root anchor.
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(WorkspaceProject {
            id: "ws-cur".to_owned(),
            name: "Current".to_owned(),
            path: ws_cur_str.clone(),
            short_badge: "CR".to_owned(),
            last_active_label: "刚刚".to_owned(),
            worktree_policy: WorktreePolicy::default(),
            is_unity_project: false,
        });
        let mut t = make_basic_thread("thr-root", "ws-cur", "根校验会话");
        t.has_unread_changes = true;
        model.threads.push(t);
        model.active_thread_id = Some("thr-root".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // P2-05: `maybe_mark_changes_read` delegates via `UiCommand::MarkChangesRead` without
        // writing `model` directly; routing through `bridge::dispatch::handle_intent` updates it.
        cx.store.signals.right_panel_open.set(true);
        cx.store
            .signals
            .right_panel_route
            .set(RightPanelRoute::Review(ReviewSubTab::Diff));
        cx.store.signals.workbench_window_active.set(true);
        assert!(ctl.maybe_mark_changes_read(&cx));
        assert!(cx.store.model.borrow().threads[0].has_unread_changes);
        let mark_intent = dispatched.borrow().last().cloned().expect("mark intent");
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_cmd| {
            Ok(workbench_core::command::SendDisposition::Queued)
        }));
        let ws_rev_before = cx.store.signals.workspace_rev.get_untracked();
        crate::bridge::dispatch::handle_intent(&cx.store, mark_intent);
        assert!(!cx.store.model.borrow().threads[0].has_unread_changes);
        assert!(cx.store.signals.workspace_rev.get_untracked() > ws_rev_before);

        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::new(StubDiffVerifier::new(BTreeMap::new())),
            DiffPreflightExecutionMode::Async,
        ));
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));

        let old_root_anchor = DiffAnchor {
            thread: "thr-root".to_owned(),
            root: ws_old_str,
            path: "src/lib.rs".to_owned(),
            base: "abcdef1234".to_owned(),
            group: GitGroup::Unstaged,
            old: false,
            number: 1,
            original: "fn a()".to_owned(),
            stale: false,
        };
        let old_root_req = PreflightReviewRequest {
            request_id: 8001,
            draft_key: "thr-root".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-root".to_owned()),
            annotations: vec![
                old_root_anchor.annotation("diff-old-root".to_owned(), "n".to_owned()),
            ],
        };
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &old_root_req),
            PreflightReviewOutcome::Blocked { .. }
        ));

        // 3. P2-08 `git_epoch` race: epoch advances while async check is in flight -> old result
        //    MUST NOT unlock/cache, AND waiting request MUST receive revalidation notice!
        let cur_root_anchor = DiffAnchor {
            thread: "thr-root".to_owned(),
            root: ws_cur_str,
            path: "src/lib.rs".to_owned(),
            base: "abcdef1234".to_owned(),
            group: GitGroup::Unstaged,
            old: false,
            number: 1,
            original: "fn a()".to_owned(),
            stale: false,
        };
        let cur_ann = cur_root_anchor.annotation("diff-cur-root".to_owned(), "n".to_owned());
        let cur_ver = cx
            .store
            .model
            .borrow_mut()
            .upsert_draft_annotation(Some("thr-root"), cur_ann.clone())
            .version;
        let cur_req = PreflightReviewRequest {
            request_id: 8002,
            draft_key: "thr-root".to_owned(),
            draft_version: cur_ver,
            host_id: None,
            thread_id: Some("thr-root".to_owned()),
            annotations: vec![cur_ann],
        };
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let notices_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test-p2-08", move |_ui, n| {
            notices_cb.borrow_mut().push(n.clone());
        });

        let started_epoch = coord.current_git_epoch();
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &cur_req),
            PreflightReviewOutcome::Loading { request_id: 8002 }
        );
        // Workspace mutates mid-flight!
        coord.bump_git_epoch();

        let fp_cur = DiffPreflightCoordinator::annotations_fingerprint(&cur_req.annotations);
        let committed = coord.complete_async_verification_at(
            &cx.store,
            8002,
            "thr-root",
            cur_ver,
            started_epoch,
            fp_cur,
            super::diff_preflight::DiffPreflightBatchResult {
                outcome: PreflightReviewOutcome::Ready,
                rebind_candidates: BTreeMap::new(),
                stale_annotation_ids: Vec::new(),
            },
        );
        assert!(!committed);
        // Waiting caller received a notice to revalidate rather than stalling forever.
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 8002);
        // Old Ready result was NOT cached -> next check starts fresh Loading under new epoch!
        let retry_req = PreflightReviewRequest {
            request_id: 8003,
            ..cur_req
        };
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &retry_req),
            PreflightReviewOutcome::Loading { request_id: 8003 }
        );

        let _ = std::fs::remove_dir_all(&base);
    });
    owner.dispose();
}

#[test]
fn r213c_p2_1_and_p2_2_strict_authoritative_root_rejects_ancestors_worktree_migration_and_empty_roots()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-main", "MainRepo", "D:/parent/repo"));
        model
            .workspaces
            .push(make_test_workspace("ws-empty-path", "Blank", "   "));
        model
            .threads
            .push(make_basic_thread("thr-main", "ws-main", "主工作区线程"));
        model.threads.push(make_basic_thread(
            "thr-orphan",
            "ws-missing",
            "无工作区线程",
        ));
        model.threads.push(make_basic_thread(
            "thr-blank-ws",
            "ws-empty-path",
            "空路径工作区线程",
        ));
        model.active_thread_id = Some("thr-main".to_owned());

        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(model, aux, cards);

        let coord = Rc::new(DiffPreflightCoordinator::new(
            Arc::new(StubDiffVerifier::new(BTreeMap::new())),
            DiffPreflightExecutionMode::Sync,
        ));
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&coord),
            Some(&cx.store),
        ));

        let make_req = |req_id: u64, tid: &str, root: &str| PreflightReviewRequest {
            request_id: req_id,
            draft_key: tid.to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some(tid.to_owned()),
            annotations: vec![
                DiffAnchor {
                    thread: tid.to_owned(),
                    root: root.to_owned(),
                    path: "src/lib.rs".to_owned(),
                    base: "abcdef1234".to_owned(),
                    group: GitGroup::Unstaged,
                    old: false,
                    number: 1,
                    original: "fn a()".to_owned(),
                    stale: false,
                }
                .annotation(format!("ann-{req_id}"), "note".to_owned()),
            ],
        };

        // 1. P2-1 (a): Ancestor roots (drive root `D:/`, parent dir `D:/parent`, traversal
        //    `D:/parent/repo/..`) MUST ALL be rejected as `Blocked`!
        for (id, bad_root) in [
            (9101, "D:/"),
            (9102, "D:/parent"),
            (9103, "D:/parent/repo/.."),
            (9104, "D:/parent/repo-other"),
        ] {
            assert!(
                matches!(
                    reviewer.review_before_submit(&cx.store, &make_req(id, "thr-main", bad_root)),
                    PreflightReviewOutcome::Blocked { .. }
                ),
                "ancestor/escape root `{bad_root}` must be blocked"
            );
        }

        // Exact match (with lexical `.`/`..` & Windows verbatim prefix) and strict subdirectory
        // under authoritative root are allowed purely in memory (zero disk canonicalize, P2-2).
        assert_eq!(
            reviewer.review_before_submit(
                &cx.store,
                &make_req(9105, "thr-main", r"\\?\D:\parent\repo\.\sub\.."),
            ),
            PreflightReviewOutcome::Ready
        );
        assert_eq!(
            reviewer.review_before_submit(
                &cx.store,
                &make_req(9106, "thr-main", "D:/parent/repo/crates/subpkg"),
            ),
            PreflightReviewOutcome::Ready
        );

        // 2. P2-1 (b): After migrating/binding the thread to a worktree, the worktree root becomes
        //    the SOLE authoritative root — the pre-migration workspace root MUST be rejected!
        cx.store.model.borrow_mut().set_thread_worktree(
            "thr-main".to_owned(),
            ThreadWorktreeInfo {
                path: "D:/worktrees/thr-main-wt".to_owned(),
                branch: "wo/wt".to_owned(),
                base_ref: Some("main".to_owned()),
            },
        );
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &make_req(9107, "thr-main", "D:/parent/repo")),
            PreflightReviewOutcome::Blocked { .. }
        ));
        assert_eq!(
            reviewer.review_before_submit(
                &cx.store,
                &make_req(9108, "thr-main", "D:/worktrees/thr-main-wt"),
            ),
            PreflightReviewOutcome::Ready
        );

        // 3. P2-1 (c): Empty / unresolved trusted root MUST fail closed (`Blocked`), NEVER pass!
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &make_req(9109, "thr-orphan", "D:/repo")),
            PreflightReviewOutcome::Blocked { .. }
        ));
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &make_req(9110, "thr-blank-ws", "D:/repo")),
            PreflightReviewOutcome::Blocked { .. }
        ));
    });
    owner.dispose();
}

#[test]
fn r213c_p2_3_rejection_reason_draft_preserved_on_disconnect_and_sent_on_retry() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, _) = make_test_ctx(WorkbenchStore::empty_state(), aux, cards);

        // Route `cx.emit` through real `bridge::dispatch::handle_intent` so `Disconnected` and
        // `Accepted` receipts exercise the exact production state machine.
        let store_for_emit = Rc::clone(&cx.store);
        let cx_real = FeatureCtx {
            store: Rc::clone(&cx.store),
            emit: Rc::new(move |intent| {
                crate::bridge::dispatch::handle_intent(&store_for_emit, intent);
            }),
            ports: Rc::clone(&cx.ports),
            window_scope: cx.window_scope,
        };
        install(&cx_real);
        let ctl = controller_for_store(&cx_real.store);

        let key = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-rej".to_owned(),
            interaction: "int-rej".to_owned(),
        };
        ctl.set_pending_reason_draft_for(key.clone(), "命令会覆盖生产配置，请先备份".to_owned());

        // 1. No live transport -> `bridge::dispatch::handle_intent` records `Disconnected` receipt.
        //    Submission returns `false` AND MUST preserve the user's rejection note draft!
        assert!(!try_submit_pending_approval(&cx_real, &ctl, &key, false));
        assert_eq!(
            ctl.pending_reason_draft_for(&key),
            "命令会覆盖生产配置，请先备份"
        );
        assert!(matches!(
            cx_real
                .store
                .interaction_submission_state(&key.to_shared_interaction_key()),
            Some(SharedSubmissionState::Failed(_))
        ));

        // 2. Restore live transport -> retry sends the exact original rejection note AND clears
        //    the draft only once accepted!
        let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        let sent_cb = Rc::clone(&sent_cmds);
        *cx_real.store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            sent_cb.borrow_mut().push(cmd);
            Ok(workbench_core::command::SendDisposition::Queued)
        }));

        assert!(try_submit_pending_approval(&cx_real, &ctl, &key, false));
        assert_eq!(ctl.pending_reason_draft_for(&key), "");
        assert!(sent_cmds.borrow().iter().any(|cmd| matches!(
            cmd,
            UiCommand::ResolveApproval {
                thread_id,
                interaction_id,
                approved: false,
                note: Some(note),
            } if thread_id == "thr-rej"
                && interaction_id == "int-rej"
                && note == "命令会覆盖生产配置，请先备份"
        )));
    });
    owner.dispose();
}

fn make_real_dispatch_ctx(model: WorkbenchStore) -> FeatureCtx {
    let aux = Rc::new(RecordingAuxPort::new());
    let cards = Rc::new(RecordingCardPort::new());
    let (cx_base, _) = make_test_ctx(model, aux, cards);
    let store_for_emit = Rc::clone(&cx_base.store);
    FeatureCtx {
        store: Rc::clone(&cx_base.store),
        emit: Rc::new(move |intent| {
            crate::bridge::dispatch::handle_intent(&store_for_emit, intent);
        }),
        ports: Rc::clone(&cx_base.ports),
        window_scope: cx_base.window_scope,
    }
}

fn deliver_core_event_through_reducer(ui: &UiStore, event: CoreEvent) {
    let mut dirty = crate::store::DirtyFlags::default();
    let mut effects = Vec::new();
    crate::bridge::reducer::reduce(ui, event, &mut dirty, &mut effects);
    ui.commit_dirty(&dirty);
    for effect in effects {
        crate::bridge::reducer::apply_ui_effect_immediate(ui, effect);
    }
}

#[test]
fn r213h_b02_library_pagination_recovers_on_sync_disconnect_backpressure_exhaustion_and_async_disconnect()
 {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-b02", "RepoB02", "D:/repo-b02"));
        let mut t = make_basic_thread("thr-b02", "ws-b02", "B02 分页恢复会话");
        t.earliest_loaded_seq = Some(40);
        model.threads.push(t);
        model.active_thread_id = Some("thr-b02".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // 1. Synchronous no-transport disconnect (no CoreEvent emitted) -> returns `false` and
        //    clears `library_history_loading` immediately!
        assert!(!request_library_older_history(&cx, &ctl));
        assert!(!ctl.is_library_history_loading());

        // 2. Shutdown closing rejection (no CoreEvent emitted) -> returns `false` and clears!
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        *cx.store.shutdown_closing.borrow_mut() = true;
        assert!(!request_library_older_history(&cx, &ctl));
        assert!(!ctl.is_library_history_loading());
        *cx.store.shutdown_closing.borrow_mut() = false;

        // 3. Backpressure 5-retry exhaustion (ZERO CoreEvent replies!) -> `page_outcomes` `Failed`
        //    clears `library_history_loading` automatically!
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading());
        for _ in 0..=crate::bridge::dispatch::MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
            let _ = crate::bridge::dispatch::retry_backpressured_commands(&cx.store);
        }
        assert!(
            !ctl.is_library_history_loading(),
            "backpressure exhaustion without any CoreEvent must clear library_history_loading"
        );

        // 4. Async transport disconnect while request is accepted in flight (ZERO CoreEvent!) ->
        //    `fail_all_reads_on_disconnect` broadcasts `PageOutcomeKind::Failed` and clears loading!
        let fail_next = Rc::new(Cell::new(false));
        let fail_next_cb = Rc::clone(&fail_next);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(move |_| {
            if fail_next_cb.get() {
                Err(CommandSendError::Disconnected)
            } else {
                Ok(SendDisposition::Queued)
            }
        }));
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading());

        fail_next.set(true);
        let _ = crate::bridge::dispatch::dispatch_core_command(
            &cx.store,
            UiCommand::RefreshModels {
                harness: HarnessKind::Codex,
            },
        );
        assert!(
            !ctl.is_library_history_loading(),
            "async disconnect without any CoreEvent must clear library_history_loading"
        );

        // 5. After reconnecting, the user can immediately request older history again!
        fail_next.set(false);
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading());
    });
    owner.dispose();
}

#[test]
fn r213h_n08_library_late_page_after_local_root_migration_is_strictly_dropped() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-old", "OldRepo", "D:/old-root"));
        let mut t = make_basic_thread("thr-n08", "ws-old", "N08 迁根会话");
        t.earliest_loaded_seq = Some(30);
        model.threads.push(t);
        model.active_thread_id = Some("thr-n08".to_owned());

        let cx = make_real_dispatch_ctx(model);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let old_key = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-n08");

        // Case A: Request older history under `D:/old-root`, then migrate the SAME thread `thr-n08`
        // to `D:/new-wt` BEFORE the page arrives (without even calling `sync_on_active_thread_change`).
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading_for(&old_key));

        cx.store.model.borrow_mut().set_thread_worktree(
            "thr-n08".to_owned(),
            ThreadWorktreeInfo {
                path: "D:/new-wt".to_owned(),
                branch: "wo/new-wt".to_owned(),
                base_ref: Some("main".to_owned()),
            },
        );
        let new_key = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-n08");
        assert_ne!(old_key, new_key);

        let late_old_page = TranscriptPage {
            thread_id: "thr-n08".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant(
                    "m-old-root",
                    "旧工作区产出了 `reports/old_root.html`",
                    "早些时候",
                    false,
                ),
            }],
            total_items: 30,
            earliest_seq: Some(10),
            latest_seq: Some(10),
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        deliver_core_event_through_reducer(
            &cx.store,
            CoreEvent::OlderTranscriptPageLoaded(late_old_page.clone()),
        );

        assert!(
            !ctl.is_library_history_loading(),
            "stale root loading state must be cleared on root mismatch"
        );
        assert!(
            ctl.inspector_pages_for(&new_key).is_empty(),
            "late page from old root MUST NOT be cached under the new migrated root!"
        );
        assert!(
            ctl.inspector_pages_for(&old_key).is_empty(),
            "late page from old root MUST be dropped after migration"
        );

        // Case B: Request under `D:/new-wt`, migrate to `D:/third-wt` AND clear loading via
        // `sync_on_active_thread_change`, then deliver a late page -> still strictly dropped!
        assert!(request_library_older_history(&cx, &ctl));
        assert!(ctl.is_library_history_loading_for(&new_key));

        cx.store.model.borrow_mut().set_thread_worktree(
            "thr-n08".to_owned(),
            ThreadWorktreeInfo {
                path: "D:/third-wt".to_owned(),
                branch: "wo/third-wt".to_owned(),
                base_ref: Some("main".to_owned()),
            },
        );
        let third_key = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-n08");
        ctl.sync_on_active_thread_change(&cx);
        assert!(!ctl.is_library_history_loading());

        deliver_core_event_through_reducer(
            &cx.store,
            CoreEvent::OlderTranscriptPageLoaded(late_old_page),
        );
        assert!(ctl.inspector_pages_for(&third_key).is_empty());
        assert!(ctl.inspector_pages_for(&new_key).is_empty());
    });
    owner.dispose();
}

#[test]
fn r213h_b04_pending_detail_withdraw_queued_approval_unlocks_and_never_replays() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-b04", "ws-b04", "B04 审批排队撤回会话");
        t.pending_interactions.push(PendingInteractionRef {
            id: "int-b04".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "执行高危脚本".to_owned(),
        });
        model.threads.push(t);
        model.active_thread_id = Some("thr-b04".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let block_transport = Rc::new(Cell::new(true));
        let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let block_cb = Rc::clone(&block_transport);
            let sent_cb = Rc::clone(&sent_cmds);
            *cx.store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if block_cb.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    sent_cb.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));
        }

        // 1. Exhaust a preceding mutating write (`MarkChangesRead`) so it blocks the write queue
        //    waiting for manual recovery (`waiting_manual = true`).
        let _ = crate::bridge::dispatch::dispatch_core_command(
            &cx.store,
            UiCommand::MarkChangesRead {
                thread_id: "thr-b04".to_owned(),
            },
        );
        for _ in 0..=crate::bridge::dispatch::MAX_MUTATING_BACKPRESSURE_RETRIES {
            let _ = crate::bridge::dispatch::retry_backpressured_commands(&cx.store);
        }

        // 2. Submit approval from 211 Pending detail -> queued behind the blocked write!
        let key = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-b04".to_owned(),
            thread: "thr-b04".to_owned(),
            interaction: "int-b04".to_owned(),
        };
        let shared_key = key.to_shared_interaction_key();
        ctl.set_pending_reason_draft_for(key.clone(), "需要人工复核命令参数".to_owned());
        assert!(try_submit_pending_approval(&cx, &ctl, &key, false));
        assert!(cx.store.is_interaction_submitting(&shared_key));
        assert!(cx.store.is_approval_queued_unaccepted(&shared_key));

        // 3. Even after transient 5s Toast expires, 211 detail renders persistent withdraw control
        //    and `withdraw_pending_queued_approval` atomically withdraws & unlocks it!
        let _ = cx.store.toast.borrow_mut().dismiss();
        let reqs = collect_pending_requests(&cx.store.model.borrow());
        ctl.select_pending_request(reqs[0].clone());
        let _rendered_detail = render_pending_subtab(cx.clone(), Rc::clone(&ctl));

        assert!(withdraw_pending_queued_approval(&cx, &ctl, &key));
        assert!(!cx.store.is_approval_queued_unaccepted(&shared_key));
        assert!(!cx.store.is_interaction_submitting(&shared_key));
        assert_eq!(
            ctl.pending_reason_draft_for(&key),
            "需要人工复核命令参数",
            "withdrawing queued rejection must restore the user's rejection note"
        );

        // 4. Unblock transport and drain ALL pending/exhausted queues -> withdrawn approval MUST
        //    replay 0 times!
        block_transport.set(false);
        let _ = crate::bridge::dispatch::retry_exhausted_commands(&cx.store);
        let _ = crate::bridge::dispatch::retry_backpressured_commands(&cx.store);
        assert_eq!(
            sent_cmds
                .borrow()
                .iter()
                .filter(|cmd| matches!(cmd, UiCommand::ResolveApproval { .. }))
                .count(),
            0,
            "withdrawn approval must NEVER replay when queues drain"
        );
    });
    owner.dispose();
}

#[test]
fn r213h_n05_rejection_reason_restores_on_async_failure_and_preserves_newer_user_edits() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-n05", "ws-n05", "N05 拒绝理由恢复会话");
        t.pending_interactions.push(PendingInteractionRef {
            id: "int-n05".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "删除临时表".to_owned(),
        });
        model.threads.push(t);
        model.active_thread_id = Some("thr-n05".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let key = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-n05".to_owned(),
            thread: "thr-n05".to_owned(),
            interaction: "int-n05".to_owned(),
        };
        let shared_key = key.to_shared_interaction_key();

        // 1. Backpressure -> `QueuedBackpressure` -> exhaust retries -> original note auto-restores!
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));
        ctl.set_pending_reason_draft_for(key.clone(), "表内仍有未归档审计记录".to_owned());
        assert!(try_submit_pending_approval(&cx, &ctl, &key, false));
        assert_eq!(ctl.pending_reason_draft_for(&key), "");

        for _ in 0..=crate::bridge::dispatch::MAX_MUTATING_BACKPRESSURE_RETRIES {
            let _ = crate::bridge::dispatch::retry_backpressured_commands(&cx.store);
        }
        assert!(matches!(
            cx.store.interaction_submission_state(&shared_key),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            ctl.pending_reason_draft_for(&key),
            "表内仍有未归档审计记录",
            "backpressure exhaustion must automatically restore the submitted rejection note"
        );

        // 2. Retry succeeds to Core (`Accepted`), then async `CoreEvent::Error` fails it ->
        //    original note auto-restores again!
        let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        let sent_cb = Rc::clone(&sent_cmds);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            sent_cb.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
        assert!(try_submit_pending_approval(&cx, &ctl, &key, false));
        assert_eq!(ctl.pending_reason_draft_for(&key), "");
        assert!(sent_cmds.borrow().iter().any(|cmd| matches!(
            cmd,
            UiCommand::ResolveApproval {
                thread_id,
                interaction_id,
                approved: false,
                note: Some(note),
            } if thread_id == "thr-n05"
                && interaction_id == "int-n05"
                && note == "表内仍有未归档审计记录"
        )));

        deliver_core_event_through_reducer(
            &cx.store,
            CoreEvent::Error {
                operation: "ResolveApproval".to_owned(),
                message: "core rejected approval".to_owned(),
            },
        );
        assert!(matches!(
            cx.store.interaction_submission_state(&shared_key),
            Some(SharedSubmissionState::Failed(_))
        ));
        assert_eq!(
            ctl.pending_reason_draft_for(&key),
            "表内仍有未归档审计记录",
            "async CoreEvent::Error must automatically restore the submitted rejection note"
        );

        // 3. If the user clears the restored note or types a NEW rejection note after unlocking,
        //    an old backup MUST NEVER resurrect cleared text or clobber the user's newer edit!
        ctl.backup_submitted_pending_reason(&key, Some(98), "应被用户清空废弃的旧理由".to_owned());
        ctl.set_pending_reason_draft_for(key.clone(), String::new());
        assert_eq!(ctl.pending_reason_draft_for(&key), "");

        ctl.backup_submitted_pending_reason(&key, Some(99), "更早的旧理由".to_owned());
        ctl.set_pending_reason_draft_for(key.clone(), "用户新输入的精确拒绝理由".to_owned());
        let _ = ctl.restore_failed_pending_reason_backups(&cx.store);
        assert_eq!(
            ctl.pending_reason_draft_for(&key),
            "用户新输入的精确拒绝理由"
        );

        // 4. Once confirmed resolved by Core, both draft and backup are permanently cleared.
        assert!(try_submit_pending_approval(&cx, &ctl, &key, false));
        let mut resolved_thread = cx.store.model.borrow().threads[0].clone();
        resolved_thread.pending_interactions.clear();
        deliver_core_event_through_reducer(
            &cx.store,
            CoreEvent::InteractionResolved {
                updated_thread: resolved_thread,
                interaction_id: "int-n05".to_owned(),
                resolution: workbench_core::model::InteractionResolution::Rejected {
                    note: Some("用户新输入的精确拒绝理由".to_owned()),
                },
            },
        );
        assert_eq!(ctl.pending_reason_draft_for(&key), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_key)
        );
    });
    owner.dispose();
}

#[test]
fn r213h_n01_preflight_cancel_bus_reclaims_in_flight_watermarks_and_bounds_entries() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-n01", "RepoN01", "D:/repo-n01"));
        model
            .threads
            .push(make_basic_thread("thr-n01", "ws-n01", "N01 取消回收会话"));
        model.active_thread_id = Some("thr-n01".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);
        let reviewer = Rc::new(DiffPreflightReviewer::new(
            Rc::clone(&ctl.preflight),
            Some(&cx.store),
        ));

        let make_diff_req = |request_id: u64, qid: &str| {
            let ann = DiffAnchor {
                thread: "thr-n01".to_owned(),
                root: "D:/repo-n01".to_owned(),
                path: "src/lib.rs".to_owned(),
                base: "abcdef1234".to_owned(),
                group: GitGroup::Unstaged,
                old: false,
                number: 1,
                original: "fn main()".to_owned(),
                stale: false,
            }
            .annotation(format!("ann-{request_id}"), "note".to_owned());
            let anns = vec![ann];
            cx.store
                .register_preflight_context(PreflightRequestContext {
                    request_id,
                    draft_key: "thr-n01".to_owned(),
                    draft_version: 1,
                    queue_item_id: Some(qid.to_owned()),
                    annotations_fingerprint: diff_annotations_fingerprint(&anns),
                });
            PreflightReviewRequest {
                request_id,
                draft_key: "thr-n01".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-n01".to_owned()),
                annotations: anns,
            }
        };

        // 1. Start queued item preflight -> recorded in `in_flight` and `latest_version_by_draft`.
        let req_1 = make_diff_req(10_001, "q-item-1");
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req_1),
            PreflightReviewOutcome::Loading { request_id: 10_001 }
        );
        assert!(ctl.preflight.has_in_flight_for("thr-n01", Some("q-item-1")));
        assert!(ctl.preflight.has_watermark_for("thr-n01", Some("q-item-1")));

        // Removing the context broadcasts `UiStore::preflight_cancelled`, reclaiming BOTH
        // `in_flight` and the queue-item watermark in `DiffPreflightCoordinator`!
        assert!(cx.store.remove_preflight_context(10_001).is_some());
        assert!(!ctl.preflight.has_in_flight_for("thr-n01", Some("q-item-1")));
        assert!(!ctl.preflight.has_watermark_for("thr-n01", Some("q-item-1")));

        // 2. Bounded capacity prefers evicting inactive queue items while preserving an active one.
        let active_req = make_diff_req(20_000, "q-active-keep");
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &active_req),
            PreflightReviewOutcome::Loading { request_id: 20_000 }
        );
        for i in 1..=280u64 {
            let qid = format!("q-stale-{i}");
            let req = make_diff_req(20_000 + i, &qid);
            let _ = reviewer.review_before_submit(&cx.store, &req);
            // Drop context directly from map without triggering cancel bus to test bounded eviction
            // preferentially shedding inactive entries.
            cx.store
                .transient
                .borrow_mut()
                .preflight_request_contexts
                .remove(&(20_000 + i));
        }
        // Trigger one more request so bounded pruning runs against inactive entries.
        let trigger_req = make_diff_req(29_999, "q-trigger");
        let _ = reviewer.review_before_submit(&cx.store, &trigger_req);
        assert!(ctl.preflight.watermark_count() <= 256);
        assert!(ctl.preflight.cached_count() <= 256);
        assert!(
            ctl.preflight
                .has_watermark_for("thr-n01", Some("q-active-keep")),
            "bounded pruning must preserve still-active preflight_context watermarks"
        );
    });
    owner.dispose();
}

#[test]
fn r213h_n04_expired_watch_inspect_clears_selected_x_without_fallback_and_keeps_x_draft() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-n04", "ws-n04", "N04 审批会话");
        t.pending_interactions.push(PendingInteractionRef {
            id: "int-x".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "仍有效的审批 X".to_owned(),
        });
        model.threads.push(t);
        model.active_thread_id = Some("thr-n04".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // 1. Pre-select live approval X and write a rejection draft for X.
        let reqs = collect_pending_requests(&cx.store.model.borrow());
        let req_x = reqs
            .into_iter()
            .find(|r| r.key.interaction == "int-x")
            .expect("live approval X");
        ctl.select_pending_request(req_x.clone());
        ctl.set_pending_reason_draft_for(req_x.key.clone(), "保留给 X 的拒绝草稿".to_owned());
        assert_eq!(
            ctl.pending_compare
                .borrow()
                .primary
                .as_ref()
                .map(|r| r.key.interaction.as_str()),
            Some("int-x")
        );

        // 2. Dispatch expired Watch `InspectApprovalPayload(Y)` where Y is NOT in pending list.
        let expired_y = InspectApprovalPayload {
            host_id: None,
            shared_workspace_id: Some("ws-n04".to_owned()),
            thread_id: "thr-n04".to_owned(),
            interaction_id: "int-y-expired".to_owned(),
        };
        crate::bridge::dispatch::handle_intent(
            &cx.store,
            UiIntent::Custom {
                domain: ACTION_DOMAIN_WORKSPACE,
                action: ACTION_INSPECT_APPROVAL.to_owned(),
                payload: expired_y.encode(),
            },
        );

        // 3. Primary MUST be cleared (NOT showing X, and rendering Pending MUST NOT auto-pick X),
        //    warning Toast is shown, and X's rejection draft stays intact!
        assert!(ctl.pending_compare.borrow().primary.is_none());
        let _rendered = render_pending_subtab(cx.clone(), Rc::clone(&ctl));
        assert!(ctl.pending_compare.borrow().primary.is_none());
        assert_eq!(
            cx.store
                .toast
                .borrow()
                .current()
                .map(|t| t.message.as_str()),
            Some("该审批已处理或已失效")
        );
        assert_eq!(
            ctl.pending_reason_draft_for(&req_x.key),
            "保留给 X 的拒绝草稿"
        );
    });
    owner.dispose();
}

#[test]
fn r213h_n07_disk_canonicalize_fails_closed_and_git_refresh_never_reads_migrated_old_root() {
    struct CountingVerifier {
        calls: Arc<AtomicUsize>,
    }

    impl DiffAnchorVerifier for CountingVerifier {
        fn verify_anchor(&self, _anchor: &DiffAnchor) -> DiffAnchorCheckResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            DiffAnchorCheckResult::Matched
        }
    }

    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let base = std::env::temp_dir().join(format!("wo-213h-n07-{}", std::process::id()));
        let old_dir = base.join("old-repo");
        let new_dir = base.join("new-wt");
        let missing_dir = base.join("does-not-exist");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&old_dir).expect("create old_dir");
        std::fs::create_dir_all(&new_dir).expect("create new_dir");

        let old_str = old_dir.to_string_lossy().into_owned();
        let new_str = new_dir.to_string_lossy().into_owned();
        let missing_str = missing_dir.to_string_lossy().into_owned();

        // 1. Disk canonicalization MUST fail closed (`false`) whenever either path cannot be
        //    canonicalized on disk (NEVER fall back to lexical `true`!).
        assert!(!verify_anchor_root_disk_canonical_blocking(
            &missing_str,
            &missing_str
        ));
        assert!(!verify_anchor_root_disk_canonical_blocking(
            &missing_str,
            &new_str
        ));
        assert!(!verify_anchor_root_disk_canonical_blocking(
            &old_str,
            &missing_str
        ));
        assert!(verify_anchor_root_disk_canonical_blocking(
            &new_str, &new_str
        ));

        // 2. Thread `thr-n07` has a Diff annotation anchored at `old_dir` (which STILL exists on
        //    disk!), then migrates to worktree `new_dir`. Git refresh MUST NEVER invoke verifier
        //    on `old_dir`!
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-n07", "OldRepo", &old_str));
        model
            .threads
            .push(make_basic_thread("thr-n07", "ws-n07", "N07 迁根刷新会话"));
        model.active_thread_id = Some("thr-n07".to_owned());

        let old_anchor = DiffAnchor {
            thread: "thr-n07".to_owned(),
            root: old_str.clone(),
            path: "src/lib.rs".to_owned(),
            base: "abcdef1234".to_owned(),
            group: GitGroup::Unstaged,
            old: false,
            number: 7,
            original: "let x = 1;".to_owned(),
            stale: false,
        };
        let ann = old_anchor.annotation("diff-old-root".to_owned(), "旧仓库批注".to_owned());
        let _ = model.upsert_draft_annotation(Some("thr-n07"), ann);
        model.set_thread_worktree(
            "thr-n07".to_owned(),
            ThreadWorktreeInfo {
                path: new_str.clone(),
                branch: "wo/new-wt".to_owned(),
                base_ref: Some("main".to_owned()),
            },
        );

        let calls = Arc::new(AtomicUsize::new(0));
        let verifier = CountingVerifier {
            calls: Arc::clone(&calls),
        };

        // Blocking refresh helper rejects migrated old root with 0 calls to verifier!
        assert_eq!(
            verify_anchor_for_git_refresh_blocking(&verifier, &old_anchor, Some(&new_str)),
            DiffAnchorCheckResult::Stale { current: None }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Synchronous `recheck_diff_annotations_with` also rejects migrated old root with 0 calls
        // to verifier, marking the anchor stale with live-version protection!
        let aux = Rc::new(RecordingAuxPort::new());
        let cards = Rc::new(RecordingCardPort::new());
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        assert_eq!(ctl.recheck_diff_annotations_with(&cx, &verifier), 1);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "Git refresh MUST NOT run verifier against the old pre-migration directory"
        );
        assert!(
            ctl.preflight.is_observed_stale("thr-n07", "diff-old-root")
                && ctl
                    .preflight
                    .rebind_candidate("thr-n07", "diff-old-root")
                    .is_none()
        );
        assert!(dispatched.borrow().iter().any(|intent| matches!(
            intent,
            UiIntent::MutateDraft {
                target_owner,
                expected_version: Some(_),
                mutation: DraftMutation::UpsertAnnotation(updated),
            } if target_owner.as_deref() == Some("thr-n07")
                && DiffAnchor::decode(updated).is_some_and(|a| a.stale)
        )));

        let _ = std::fs::remove_dir_all(&base);
    });
    owner.dispose();
}

#[test]
fn r213h_n10_mark_changes_read_clears_dedup_on_disconnect_rollback_and_succeeds_after_reconnect() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-n10", "ws-n10", "N10 已读回滚会话");
        t.has_unread_changes = true;
        model.threads.push(t);
        model.active_thread_id = Some("thr-n10".to_owned());

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        cx.store.signals.right_panel_open.set(true);
        cx.store
            .signals
            .right_panel_route
            .set(RightPanelRoute::Review(ReviewSubTab::Diff));
        cx.store.signals.workbench_window_active.set(true);

        // 1. Disconnected (no live transport) -> `bridge/dispatch.rs` rolls `has_unread_changes`
        //    back to `true`, and `maybe_mark_changes_read` MUST drop `"thr-n10"` from its dedup set!
        assert!(ctl.maybe_mark_changes_read(&cx));
        assert!(cx.store.model.borrow().threads[0].has_unread_changes);
        assert!(
            !ctl.marked_changes_read_threads.borrow().contains("thr-n10"),
            "dedup marker must be removed when MarkChangesRead is rolled back on disconnect"
        );

        // 2. Reconnect WITHOUT receiving any new `TurnChangesUpdated` -> re-entering Diff submits
        //    `MarkChangesRead`, clears `has_unread_changes`, and retains the dedup marker!
        let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        let sent_cb = Rc::clone(&sent_cmds);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            sent_cb.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));

        assert!(ctl.maybe_mark_changes_read(&cx));
        assert!(!cx.store.model.borrow().threads[0].has_unread_changes);
        assert!(ctl.marked_changes_read_threads.borrow().contains("thr-n10"));
        assert_eq!(
            sent_cmds
                .borrow()
                .iter()
                .filter(|cmd| matches!(
                    cmd,
                    UiCommand::MarkChangesRead { thread_id } if thread_id == "thr-n10"
                ))
                .count(),
            1
        );

        // 3. Subsequent call while already read does not re-emit `MarkChangesRead`.
        assert!(!ctl.maybe_mark_changes_read(&cx));
        assert_eq!(sent_cmds.borrow().len(), 1);
    });
    owner.dispose();
}

#[test]
fn wo213j_c02_library_generation_mismatch_late_failed_isolation_and_orphan_self_heal() {
    use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};

    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-c02", "RepoC02", "D:/repo-c02"));
        let mut t = make_basic_thread("thr-c02", "ws-c02", "C02 检视器分页收敛会话");
        t.earliest_loaded_seq = Some(40);
        model.threads.push(t);
        model.active_thread_id = Some("thr-c02".to_owned());

        let cx = make_real_dispatch_ctx(model);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let target_key = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-c02");

        // 1. Old-generation late `Failed` with the SAME `(thread_id, cursor_seq)` MUST NOT clear
        //    a newer active generation's `library_history_loading` while coordinator still tracks
        //    the new generation (`C02` / `R-213h P2-2`).
        assert!(request_library_older_history(&cx, &ctl));
        let active_gen = ctl
            .library_history_loading
            .borrow()
            .as_ref()
            .expect("loading bound")
            .generation;
        assert!(active_gen >= 1);
        // Simulate a newer generation (bump to `active_gen + 1`) occupying coordinator & loading.
        let newer_gen = active_gen + 1;
        {
            let mut coord = cx.store.page_coordinator.borrow_mut();
            coord.inspector_older_generation = newer_gen;
            if let Some(ref mut req) = coord.older_in_flight {
                req.generation = newer_gen;
            }
            if let Some(ref mut req) = coord.older_pending_dispatch {
                req.generation = newer_gen;
            }
        }
        ctl.bind_library_history_loading_generation(&target_key, 40, newer_gen);

        cx.store.page_outcomes.notify(
            &cx.store,
            &PageOutcomeNotice {
                consumer: PageConsumer::LibraryInspector,
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-c02".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 40,
                generation: active_gen,
                outcome: PageOutcomeKind::Failed {
                    reason: "stale older gen failed".to_owned(),
                },
            },
        );
        assert!(
            ctl.is_library_history_loading_for(&target_key),
            "late Failed from an older generation must NOT clear newer active loading"
        );

        // 2. Generation mismatch on a landed page (e.g. Lagged rewrote queued B's generation from
        //    `newer_gen` to `newer_gen + 1`, so coordinator no longer holds `newer_gen`) MUST drop
        //    the mismatched page AND release `library_history_loading` so immediate retry works!
        {
            let mut coord = cx.store.page_coordinator.borrow_mut();
            coord.older_in_flight = None;
            coord.older_pending_dispatch = None;
            coord.queued_older_inspector = None;
            coord.extra_queued_older_inspector.clear();
        }
        let mismatched_page = TranscriptPage {
            thread_id: "thr-c02".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 20,
                item: TranscriptItem::assistant("m-20", "old page", "09:00", false),
            }],
            total_items: 40,
            earliest_seq: Some(20),
            latest_seq: Some(20),
            has_more: true,
            has_newer: true,
            payload_blobs: Vec::new(),
        };
        cx.store.transient.borrow_mut().library_inspector_page = Some(mismatched_page);
        cx.store.page_outcomes.notify(
            &cx.store,
            &PageOutcomeNotice {
                consumer: PageConsumer::LibraryInspector,
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-c02".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 40,
                generation: newer_gen + 1,
                outcome: PageOutcomeKind::Landed {
                    items_count: 1,
                    applied_count: 1,
                    has_more: true,
                    earliest_seq: Some(20),
                    latest_seq: Some(20),
                },
            },
        );
        assert!(
            !ctl.is_library_history_loading(),
            "dropping a generation-mismatched page with no active coordinator slot for st.generation must release loading"
        );
        assert!(
            ctl.inspector_pages_for(&target_key).is_empty(),
            "mismatched page itself must remain dropped"
        );
        assert!(
            request_library_older_history(&cx, &ctl),
            "user must be able to immediately retry loading after a dropped mismatched terminal page"
        );

        // 3. Orphaned loading self-healing guard in `request_library_older_history`: if loading is
        //    still armed while `PageCoordinatorState` has zero `LibraryInspector` slots, a fresh
        //    call clears the orphan and succeeds immediately.
        {
            let mut coord = cx.store.page_coordinator.borrow_mut();
            coord.older_in_flight = None;
            coord.older_pending_dispatch = None;
            coord.queued_older_inspector = None;
            coord.extra_queued_older_inspector.clear();
        }
        assert!(ctl.is_library_history_loading());
        assert!(
            request_library_older_history(&cx, &ctl),
            "orphaned library_history_loading with empty coordinator must self-heal on retry"
        );
        assert!(ctl.is_library_history_loading_for(&target_key));
    });
    owner.dispose();
}

#[test]
fn wo213j_d08_pending_reason_backup_reclaimed_on_snapshot_settlement_and_bounded() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut t = make_basic_thread("thr-d08", "ws-d08", "D08 快照结算备份回收");
        t.pending_interactions.push(PendingInteractionRef {
            id: "int-d08-a".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "待审批 A".to_owned(),
        });
        t.pending_interactions.push(PendingInteractionRef {
            id: "int-d08-b".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "待审批 B".to_owned(),
        });
        model.threads.push(t);
        model.active_thread_id = Some("thr-d08".to_owned());

        let cx = make_real_dispatch_ctx(model);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let key_a = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-d08".to_owned(),
            thread: "thr-d08".to_owned(),
            interaction: "int-d08-a".to_owned(),
        };
        let key_b = PendingTarget {
            remote: false,
            host: "local".to_owned(),
            workspace: "ws-d08".to_owned(),
            thread: "thr-d08".to_owned(),
            interaction: "int-d08-b".to_owned(),
        };
        let shared_a = key_a.to_shared_interaction_key();
        let shared_b = key_b.to_shared_interaction_key();

        ctl.set_pending_reason_draft_for(key_a.clone(), "拒绝理由 A".to_owned());
        ctl.set_pending_reason_draft_for(key_b.clone(), "拒绝理由 B".to_owned());
        assert!(try_submit_pending_approval(&cx, &ctl, &key_a, false));
        assert!(try_submit_pending_approval(&cx, &ctl, &key_b, false));
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_a)
        );
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_b)
        );

        // Simulate pure authoritative snapshot settlement WITHOUT `InteractionResolved`:
        // clear shared locks to `None` and remove both interactions from `pending_interactions`.
        cx.store.clear_interaction_submission(&shared_a);
        cx.store.clear_interaction_submission(&shared_b);
        cx.store.model.borrow_mut().threads[0]
            .pending_interactions
            .clear();

        // 1. Key-level reconcile (`pending_reason_draft_for`) reclaims `shared_a` immediately
        //    without resurrecting the draft.
        assert_eq!(ctl.pending_reason_draft_for(&key_a), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_a),
            "reconcile_failed_pending_reason_for_key must reclaim settled backup"
        );

        // 2. Batch reconcile (`restore_failed_pending_reason_backups`) reclaims `shared_b` too.
        assert_eq!(ctl.restore_failed_pending_reason_backups(&cx.store), 0);
        assert!(
            ctl.submitted_pending_reason_backups.borrow().is_empty(),
            "batch restore must reclaim backups settled via snapshot disappearance"
        );

        // 3. Bounded capacity cap (`<= 256`) prevents unbounded memory growth.
        for idx in 0..280u32 {
            let k = PendingTarget {
                remote: false,
                host: "local".to_owned(),
                workspace: "ws-d08".to_owned(),
                thread: "thr-d08".to_owned(),
                interaction: format!("int-cap-{idx}"),
            };
            ctl.backup_submitted_pending_reason(&k, Some(idx as u64), format!("note {idx}"));
        }
        assert!(
            ctl.submitted_pending_reason_backups.borrow().len() <= 256,
            "submitted_pending_reason_backups must remain bounded at <= 256 entries"
        );
    });
    owner.dispose();
}

#[test]
fn wo213j_d09_remote_pending_reason_clear_isolates_shared_workspace_id() {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut host_state = RemoteHostSidebarState::default();
        host_state
            .pending_interactions
            .push(RemotePendingInteraction {
                host_id: "host-h".to_owned(),
                shared_workspace_id: "ws-1".to_owned(),
                thread_id: "thr-dup".to_owned(),
                thread_title: "工作区 1 会话".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "int-dup".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "WS1 审批".to_owned(),
                updated_at_ms: 100,
            });
        host_state
            .pending_interactions
            .push(RemotePendingInteraction {
                host_id: "host-h".to_owned(),
                shared_workspace_id: "ws-2".to_owned(),
                thread_id: "thr-dup".to_owned(),
                thread_title: "工作区 2 会话".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "int-dup".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "WS2 审批".to_owned(),
                updated_at_ms: 101,
            });
        model
            .remote_host_states
            .insert("host-h".to_owned(), host_state);

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let key_ws1 = PendingTarget {
            remote: true,
            host: "host-h".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-dup".to_owned(),
            interaction: "int-dup".to_owned(),
        };
        let key_ws2 = PendingTarget {
            remote: true,
            host: "host-h".to_owned(),
            workspace: "ws-2".to_owned(),
            thread: "thr-dup".to_owned(),
            interaction: "int-dup".to_owned(),
        };
        let shared_ws1 = key_ws1.to_shared_interaction_key();
        let shared_ws2 = key_ws2.to_shared_interaction_key();

        // Seed drafts, in-flight submission locks, and submitted backups for BOTH workspaces on
        // the same remote host.
        ctl.set_pending_reason_draft_for(key_ws1.clone(), "WS1 草稿".to_owned());
        ctl.set_pending_reason_draft_for(key_ws2.clone(), "WS2 重要草稿".to_owned());
        assert!(cx.store.begin_interaction_submission(shared_ws1.clone()));
        assert!(cx.store.begin_interaction_submission(shared_ws2.clone()));
        ctl.backup_submitted_pending_reason(&key_ws1, Some(1), "WS1 备份".to_owned());
        ctl.backup_submitted_pending_reason(&key_ws2, Some(2), "WS2 重要备份".to_owned());

        // 1. Explicit `shared_workspace_id = Some("ws-1")` clears ONLY ws-1, leaving ws-2 intact.
        ctl.clear_pending_reason_and_backup_for(true, "host-h", Some("ws-1"), "thr-dup", "int-dup");
        assert_eq!(ctl.pending_reason_draft_for(&key_ws1), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws1)
        );
        assert_eq!(ctl.pending_reason_draft_for(&key_ws2), "WS2 重要草稿");
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws2)
        );

        // 2. Event without `shared_workspace_id` (`RemoteInteractionResolved`) when ws-1 settled
        //    (removed from `pending_interactions`) while ws-2 is still live MUST clear ws-1 ONLY
        //    and preserve ws-2's draft, backup, and selected primary!
        ctl.set_pending_reason_draft_for(key_ws1.clone(), "WS1 二次草稿".to_owned());
        ctl.backup_submitted_pending_reason(&key_ws1, Some(3), "WS1 二次备份".to_owned());
        let ws2_req = collect_pending_requests(&cx.store.model.borrow())
            .into_iter()
            .find(|r| r.key == key_ws2)
            .expect("ws-2 pending request");
        ctl.select_pending_request(ws2_req);

        // Remove ws-1's pending interaction from authoritative model while keeping ws-2 live.
        if let Some(st) = cx
            .store
            .model
            .borrow_mut()
            .remote_host_states
            .get_mut("host-h")
        {
            st.pending_interactions
                .retain(|p| p.shared_workspace_id != "ws-1");
        }
        cx.store.event_observers.notify(
            &cx.store,
            &CoreEvent::RemoteInteractionResolved {
                host_id: "host-h".to_owned(),
                thread_id: "thr-dup".to_owned(),
                interaction_id: "int-dup".to_owned(),
                resolved: true,
                already_resolved: false,
                resolution: None,
                state: ThreadRunState::Idle,
                pending_interactions: Vec::new(),
            },
        );

        assert_eq!(ctl.pending_reason_draft_for(&key_ws1), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws1),
            "resolved ws-1 backup must be cleared"
        );
        assert_eq!(
            ctl.pending_reason_draft_for(&key_ws2),
            "WS2 重要草稿",
            "live ws-2 draft MUST NOT be cleared by ws-1's RemoteInteractionResolved"
        );
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws2),
            "live ws-2 backup MUST NOT be cleared by ws-1's RemoteInteractionResolved"
        );
        assert_eq!(
            ctl.pending_compare
                .borrow()
                .primary
                .as_ref()
                .map(|r| r.key.workspace.as_str()),
            Some("ws-2"),
            "live ws-2 selected primary MUST NOT be cleared by ws-1's RemoteInteractionResolved"
        );
    });
    owner.dispose();
}

#[test]
fn wo213l_f06_real_library_root_migration_same_cursor_binds_new_gen_and_caches_first_try() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::SequencedEvent;
    use workbench_core::control::SubscriberFrame;

    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model
            .workspaces
            .push(make_test_workspace("ws-f06", "RepoF06", "D:/repo-r1"));
        let mut t = make_basic_thread("thr-f06", "ws-f06", "F06 迁根同游标会话");
        t.earliest_loaded_seq = Some(50);
        model.threads.push(t);
        model.active_thread_id = Some("thr-f06".to_owned());

        let cx = make_real_dispatch_ctx(model);
        *cx.store.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let target_r1 = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-f06");

        // 1. Dispatch real `request_library_older_history` under old root R1 (before_seq=50) ->
        //    `gen 1` in flight, bound to R1.
        assert!(request_library_older_history(&cx, &ctl));
        assert_eq!(
            ctl.library_history_loading
                .borrow()
                .as_ref()
                .expect("R1 loading state")
                .generation,
            1
        );

        // 2. Migrate thread worktree root R1 -> R2 and immediately call REAL
        //    `request_library_older_history` at the SAME cursor `before_seq=50` without any
        //    manual generation rebinding!
        cx.store.model.borrow_mut().set_thread_worktree(
            "thr-f06",
            ThreadWorktreeInfo {
                path: "D:/repo-r2".to_owned(),
                branch: "wt-r2".to_owned(),
                base_ref: None,
            },
        );
        let target_r2 = local_library_target_key_for_thread(&cx.store.model.borrow(), "thr-f06");
        assert_ne!(target_r1, target_r2);
        ctl.sync_on_active_thread_change(&cx);
        assert!(!ctl.is_library_history_loading());

        assert!(
            request_library_older_history(&cx, &ctl),
            "F06: immediate same-cursor retry under R2 must succeed"
        );
        assert_eq!(
            ctl.library_history_loading
                .borrow()
                .as_ref()
                .expect("R2 loading state")
                .generation,
            2,
            "F06: 211 must skip invalidated gen 1 and bind valid gen 2 for R2"
        );
        assert!(ctl.is_library_history_loading_for(&target_r2));

        // 3. Old root R1 page returns -> parent reducer marks gen 1 invalid, emits `Failed(gen 1)`,
        //    does NOT populate `library_inspector_page`, and promotes R2 (`gen 2`)!
        let mut drv = crate::bridge::pump::PumpDriver::new();
        let out_r1 = drv.process_frames(
            &cx.store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-f06".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 40,
                        item: TranscriptItem::assistant(
                            "m-r1-old",
                            "旧根生成了 `assets/r1.png`",
                            "09:00",
                            false,
                        ),
                    }],
                    total_items: 100,
                    earliest_seq: Some(40),
                    latest_seq: Some(49),
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                }),
            })],
            1,
        );
        assert!(
            ctl.is_library_history_loading_for(&target_r2),
            "F06: Failed(gen 1) from R1 must preserve R2's gen 2 loading state"
        );
        assert!(
            ctl.inspector_pages_for(&target_r2).is_empty(),
            "F06: R1 page must NEVER enter R2 cache"
        );
        assert_eq!(out_r1.commands.len(), 1);
        let meta_r2 = out_r1.command_read_metas[0]
            .clone()
            .expect("promoted R2 read meta");
        assert!(
            crate::bridge::dispatch::dispatch_tracked_read_command(
                &cx.store,
                out_r1.commands[0].clone(),
                meta_r2,
            )
            .is_ok()
        );

        // 4. R2's gen 2 real page returns -> parent emits `Landed(gen 2)`, 211 merges into R2
        //    cache on the VERY FIRST TRY and clears loading cleanly!
        let _ = drv.process_frames(
            &cx.store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-f06".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 40,
                        item: TranscriptItem::assistant(
                            "m-r2-fresh",
                            "新根生成了 `assets/r2.png`",
                            "09:10",
                            false,
                        ),
                    }],
                    total_items: 100,
                    earliest_seq: Some(40),
                    latest_seq: Some(49),
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                }),
            })],
            2,
        );
        assert!(
            !ctl.is_library_history_loading(),
            "F06: landing gen 2 must clear library_history_loading cleanly"
        );
        let r2_pages = ctl.inspector_pages_for(&target_r2);
        assert_eq!(
            r2_pages.len(),
            1,
            "F06: R2 gen 2 page must be cached into R2 on the first try"
        );
        assert_eq!(r2_pages[0].items[0].item.id(), "m-r2-fresh");
        assert!(ctl.inspector_pages_for(&target_r1).is_empty());
    });
    owner.dispose();
}

#[test]
fn wo213l_f09_real_pump_dual_workspace_remote_interaction_resolved_preserves_both_without_active_view()
 {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::SequencedEvent;
    use workbench_core::control::SubscriberFrame;

    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(|| {
        let mut model = WorkbenchStore::empty_state();
        let mut host_state = RemoteHostSidebarState::default();
        host_state
            .pending_interactions
            .push(RemotePendingInteraction {
                host_id: "host-f09".to_owned(),
                shared_workspace_id: "ws-1".to_owned(),
                thread_id: "thr-f09".to_owned(),
                thread_title: "共享空间 1".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "int-f09".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "WS1 审批".to_owned(),
                updated_at_ms: 100,
            });
        host_state
            .pending_interactions
            .push(RemotePendingInteraction {
                host_id: "host-f09".to_owned(),
                shared_workspace_id: "ws-2".to_owned(),
                thread_id: "thr-f09".to_owned(),
                thread_title: "共享空间 2".to_owned(),
                harness: HarnessKind::Codex,
                interaction_id: "int-f09".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "WS2 审批".to_owned(),
                updated_at_ms: 101,
            });
        model
            .remote_host_states
            .insert("host-f09".to_owned(), host_state);

        let cx = make_real_dispatch_ctx(model);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        let key_ws1 = PendingTarget {
            remote: true,
            host: "host-f09".to_owned(),
            workspace: "ws-1".to_owned(),
            thread: "thr-f09".to_owned(),
            interaction: "int-f09".to_owned(),
        };
        let key_ws2 = PendingTarget {
            remote: true,
            host: "host-f09".to_owned(),
            workspace: "ws-2".to_owned(),
            thread: "thr-f09".to_owned(),
            interaction: "int-f09".to_owned(),
        };
        let shared_ws1 = key_ws1.to_shared_interaction_key();
        let shared_ws2 = key_ws2.to_shared_interaction_key();

        ctl.set_pending_reason_draft_for(key_ws1.clone(), "WS1 拒绝草稿".to_owned());
        ctl.set_pending_reason_draft_for(key_ws2.clone(), "WS2 拒绝草稿".to_owned());
        assert!(cx.store.begin_interaction_submission(shared_ws1.clone()));
        assert!(cx.store.begin_interaction_submission(shared_ws2.clone()));
        ctl.backup_submitted_pending_reason(&key_ws1, Some(1), "WS1 备份".to_owned());
        ctl.backup_submitted_pending_reason(&key_ws2, Some(2), "WS2 备份".to_owned());

        // 1. No active remote view -> deliver fieldless `RemoteInteractionResolved` through REAL
        //    `PumpDriver` (reducer clears `host_state.pending_interactions` for `thr-f09` BEFORE
        //    211's observer runs). With 2 colliding workspaces and no disambiguating active view,
        //    211 MUST conservatively preserve BOTH drafts & backups rather than blindly double-deleting!
        let mut drv = crate::bridge::pump::PumpDriver::new();
        let _ = drv.process_frames(
            &cx.store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "host-f09".to_owned(),
                    thread_id: "thr-f09".to_owned(),
                    interaction_id: "int-f09".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: None,
                    state: ThreadRunState::Idle,
                    pending_interactions: Vec::new(),
                },
            })],
            1,
        );
        assert!(
            cx.store
                .model
                .borrow()
                .remote_host_states
                .get("host-f09")
                .is_none_or(|st| st.pending_interactions.is_empty()),
            "real reducer should have cleared host_state.pending_interactions for thr-f09"
        );
        assert_eq!(
            ctl.pending_reason_draft_for(&key_ws1),
            "WS1 拒绝草稿",
            "F09: ambiguous fieldless RemoteInteractionResolved must NOT blindly delete ws-1 draft"
        );
        assert_eq!(
            ctl.pending_reason_draft_for(&key_ws2),
            "WS2 拒绝草稿",
            "F09: ambiguous fieldless RemoteInteractionResolved must NOT blindly delete ws-2 draft"
        );
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws1),
            "F09: ws-1 backup must be conservatively preserved when ambiguous"
        );
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws2),
            "F09: ws-2 backup must be conservatively preserved when ambiguous"
        );

        // 2. When `active_remote_thread` IS viewing `ws-1`, a fieldless `RemoteInteractionResolved`
        //    clears ONLY `ws-1` and preserves `ws-2`.
        let summary_ws1 = RemoteThreadSummary {
            host_id: "host-f09".to_owned(),
            shared_workspace_id: "ws-1".to_owned(),
            thread_id: "thr-f09".to_owned(),
            title: "共享空间 1".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 100,
            total_transcript_items: 1,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let snap_ws1 = TranscriptPage {
            thread_id: "thr-f09".to_owned(),
            items: Vec::new(),
            total_items: 0,
            earliest_seq: None,
            latest_seq: None,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        cx.store.model.borrow_mut().active_remote_thread =
            Some(ActiveRemoteThreadState::from_opened(
                "host-f09".to_owned(),
                "Host F09".to_owned(),
                summary_ws1,
                snap_ws1,
                1,
            ));
        let _ = drv.process_frames(
            &cx.store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "host-f09".to_owned(),
                    thread_id: "thr-f09".to_owned(),
                    interaction_id: "int-f09".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: None,
                    state: ThreadRunState::Idle,
                    pending_interactions: Vec::new(),
                },
            })],
            2,
        );
        assert_eq!(ctl.pending_reason_draft_for(&key_ws1), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws1)
        );
        assert_eq!(ctl.pending_reason_draft_for(&key_ws2), "WS2 拒绝草稿");
        assert!(
            ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws2)
        );

        // 3. Now only ONE workspace (`ws-2`) remains stored -> clearing `active_remote_thread` and
        //    delivering `RemoteInteractionResolved` clears the unique remaining `ws-2` normally!
        cx.store.model.borrow_mut().active_remote_thread = None;
        let _ = drv.process_frames(
            &cx.store,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::RemoteInteractionResolved {
                    host_id: "host-f09".to_owned(),
                    thread_id: "thr-f09".to_owned(),
                    interaction_id: "int-f09".to_owned(),
                    resolved: true,
                    already_resolved: false,
                    resolution: None,
                    state: ThreadRunState::Idle,
                    pending_interactions: Vec::new(),
                },
            })],
            3,
        );
        assert_eq!(ctl.pending_reason_draft_for(&key_ws2), "");
        assert!(
            !ctl.submitted_pending_reason_backups
                .borrow()
                .contains_key(&shared_ws2)
        );
    });
    owner.dispose();
}
