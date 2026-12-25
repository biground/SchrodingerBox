//! Comprehensive unit tests for WO-211 (`features/workspace/**`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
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

use crate::contracts::{
    AuxSlotPort, CardRenderPort, CardTargetContext, DraftMutation, FeatureCtx, FeaturePorts,
    FilesSubTab, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer,
    PaletteCommandRegistry, PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
    PreflightReviewRequest, ReviewSubTab, RightPanelRoute, SessionSubTab, ToastActionIntent,
    UiIntent, WindowScope,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{ActiveThreadSignal, UiStore};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone, UiPreferences};

use super::diff_preflight::{
    DEFAULT_DIFF_MAX_RENDER_LINES, DiffAnchor, DiffAnchorCheckResult, DiffAnchorVerifier,
    DiffPreflightCoordinator, DiffPreflightExecutionMode, DiffPreflightReviewer, GitGroup, GitRow,
    GitSnapshot, parse_git_status, plan_diff_render_lines,
};
use super::files_library::{
    AssetKind, LibraryFilter, MAX_HTML_SKELETON_READ_BYTES, collect_session_assets,
    parse_html_skeleton, partition_library_assets, read_html_skeleton_bounded,
    request_library_older_history, validate_html_preview_path,
};
use super::files_tree::{
    REMOTE_FILES_PERMISSION_DENIED_MESSAGE, RemoteFileBrowserState,
    collect_visible_local_tree_rows, render_workspace_tree_subtab,
};
use super::review_diff::DiffSectionMode;
use super::review_pending::{
    PendingCompareState, PendingRequest, PendingTarget, collect_pending_requests,
    render_pending_subtab,
};
use super::session_context::{
    TokenWindowSource, build_session_context, compute_context_token_breakdown,
};
use super::{
    CONTROLLERS, controller_for_store, install, mount, parse_remote_op_pair, show_workspace_toast,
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
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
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

        // Double-submit guard blocks duplicate submit for BOTH same key and any other key,
        // and `clear_selected_pending` (e.g. clicking Back) MUST NOT release an in-flight remote lock (`§3-6`).
        assert!(ctl.begin_pending_submit(key_b.clone()));
        assert!(!ctl.begin_pending_submit(key_b.clone()));
        assert!(!ctl.begin_pending_submit(key_a.clone()));
        ctl.clear_selected_pending();
        assert!(!ctl.begin_pending_submit(key_a.clone()));
        ctl.finish_local_pending_submit(&key_b);
        assert!(ctl.begin_pending_submit(key_a.clone()));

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
        let (cx, dispatched) = make_test_ctx(model, aux, cards);
        install(&cx);
        let ctl = controller_for_store(&cx.store);

        // Single-flight history pagination: second click while in-flight is ignored.
        assert!(request_library_older_history(&cx, &ctl));
        assert!(!request_library_older_history(&cx, &ctl));
        assert_eq!(dispatched.borrow().len(), 1);

        // Error clears single-flight lock cleanly.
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

        // `maybe_mark_changes_read` clears `has_unread_changes` in memory, bumps workspace/sidebar
        // signals (`§3-4`), AND dispatches `MarkChangesRead`.
        cx.store.signals.right_panel_open.set(true);
        cx.store
            .signals
            .right_panel_route
            .set(RightPanelRoute::Review(ReviewSubTab::Diff));
        cx.store.signals.workbench_window_active.set(true);
        let ws_rev_before = cx.store.signals.workspace_rev.get_untracked();
        let sb_rev_before = cx.store.signals.sidebar_rev.get_untracked();
        assert!(ctl.maybe_mark_changes_read(&cx));
        assert!(!cx.store.model.borrow().threads[0].has_unread_changes);
        assert!(cx.store.signals.workspace_rev.get_untracked() > ws_rev_before);
        assert!(cx.store.signals.sidebar_rev.get_untracked() > sb_rev_before);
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
    let (owner, ()) = create_root(|| {
        let base = std::env::temp_dir().join(format!("sb-wo211-git-switch-{}", std::process::id()));
        let dir_a = base.join("repo_a");
        let dir_b = base.join("repo_b");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir_a).expect("create dir_a");
        std::fs::create_dir_all(&dir_b).expect("create dir_b");
        let dir_a_str = dir_a.to_string_lossy().to_string();
        let dir_b_str = dir_b.to_string_lossy().to_string();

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

        let _el = mount(cx.clone());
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

        let _ = std::fs::remove_dir_all(&base);
    });
    owner.dispose();
}
