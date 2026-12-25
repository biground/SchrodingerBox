//! Comprehensive unit tests for WO-211 (`features/workspace/**`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::layout::{RightPanelTab, WindowChromeMode};
use workbench_core::model::{
    ActiveRemoteThreadState, ApprovalDetail, ApprovalTargetKind, DraftAnnotation, HarnessKind,
    InteractionCard, InteractionPayload, PendingInteractionKind, PendingInteractionRef,
    RemoteHostSidebarState, SequencedTranscriptItem, ThreadRunState, ThreadSummary,
    ThreadWorktreeInfo, TranscriptItem, TranscriptPage, TurnMetrics, UnifiedDiffFile,
    WorkbenchStore,
};
use workbench_core::peer::{RemoteDirEntry, RemotePendingInteraction, RemoteThreadSummary};
use workbench_core::theme::ThemeMode;

use crate::contracts::{
    AuxSlotPort, CardRenderPort, CardTargetContext, FeatureCtx, FeaturePorts, FilesSubTab,
    PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer,
    PaletteCommandRegistry, PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
    PreflightReviewRequest, ReviewSubTab, RightPanelRoute, SessionSubTab, UiIntent, WindowScope,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::UiStore;
use crate::theme::UiPreferences;

use super::diff_preflight::{
    DEFAULT_DIFF_MAX_RENDER_LINES, DiffAnchor, DiffAnchorCheckResult, DiffAnchorVerifier,
    DiffPreflightCoordinator, DiffPreflightExecutionMode, DiffPreflightReviewer, GitGroup,
    parse_git_status, plan_diff_render_lines,
};
use super::files_library::{
    AssetKind, LibraryFilter, collect_session_assets, parse_html_skeleton,
    partition_library_assets, request_library_older_history,
};
use super::files_tree::{
    REMOTE_FILES_PERMISSION_DENIED_MESSAGE, RemoteFileBrowserState, collect_visible_local_tree_rows,
};
use super::review_pending::{PendingCompareState, collect_pending_requests, render_pending_subtab};
use super::session_context::{
    TokenWindowSource, build_session_context, compute_context_token_breakdown,
};
use super::{controller_for_store, install, mount};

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

    // 3. Large diff folding plan (> DEFAULT_DIFF_MAX_RENDER_LINES = 240).
    let mut raw_diff = String::from("@@ -1,1 +1,320 @@\n");
    for i in 1..=320 {
        raw_diff.push_str(&format!("+line {i}\n"));
    }
    let big_file = UnifiedDiffFile::from_unified_diff("src/big.rs", &raw_diff, true);
    let folded = plan_diff_render_lines(&big_file, Some(DEFAULT_DIFF_MAX_RENDER_LINES));
    assert_eq!(folded.total_lines, 320);
    assert_eq!(folded.visible_lines, DEFAULT_DIFF_MAX_RENDER_LINES);
    assert_eq!(folded.omitted_lines, 320 - DEFAULT_DIFF_MAX_RENDER_LINES);

    let full = plan_diff_render_lines(&big_file, None);
    assert_eq!(full.visible_lines, 320);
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
    }
}
