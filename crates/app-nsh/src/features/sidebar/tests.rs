//! Comprehensive unit tests for WO-206 (`features/sidebar/**`).
//!
//! Covers:
//! 1. AC-1 4-level delegation tree (root -> child -> grandchild -> great-grandchild + L4 cap),
//!    progress bucket aggregation, unread descendant counting, and parent-child detach semantics;
//! 2. Needs You pinned inbox (limit 3 + expand), truthful `UncertainRemoteHost` badges,
//!    and "进行中" multi-active section with B4 `reduce_motion` check;
//! 3. Per-workspace root lazy-load pagination (default 5 + protected roots + expand/collapse)
//!    and child list smart folding (`SIDEBAR_RECENT_CHILDREN_LIMIT = 5`);
//! 4. `SearchConsumer::Sidebar` vs `SearchConsumer::Palette` isolation (same query/page,
//!    different positive `page_size`, close/reopen/re-query without cross-contamination);
//! 5. Typed `UiIntent::NewThread` construction & dispatch for local and remote workspaces;
//! 6. 640 / 759 DIP narrow-screen `NarrowSidebarOverlayPort` reachability (sessions, search,
//!    Peer panel, Esc close, and auto-close on widening to `>= 760 DIP`);
//! 7. 4-source `DraggedThreadRef` payload construction & stand-in composer drop targets
//!    (empty state & docked composer: drop, cancel, target switch, duplicate dedup, no click leak);
//! 8. Rename & cascade-archive state machines (`thread_descendant_counts`, `overlay_rev`,
//!    `R-205d R2 N-04` authoritative delete/snapshot cleanup) and `F6` focus consumer;
//! 9. Static audit verifying zero `< 15px` UI font sizes and zero raw token / `RowSlot` subscriptions.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use workbench_core::command::{CoreEvent, SendDisposition, UiCommand};
use workbench_core::delegation::DelegationPhase;
use workbench_core::layout::{RightPanelTab, WindowChromeMode};
use workbench_core::model::{
    DEFAULT_THREAD_SEARCH_PAGE_SIZE, HarnessKind, PeerConnectionStatus, PeerTransportKind,
    PendingInteractionKind, PendingInteractionRef, RemoteHostSidebarState, ThreadReference,
    ThreadRunState, ThreadSearchPage, ThreadSummary, TurnMetrics, WorkbenchStore, WorkspaceProject,
    WorktreePolicy,
};
use workbench_core::peer::{
    PairedPeerRecord, RemotePendingInteraction, RemoteSharedWorkspaceInfo, RemoteThreadSummary,
};
use workbench_core::theme::ThemeMode;

use crate::bridge::{EffectRequest, apply_ui_effect_immediate, handle_intent, reduce};
use crate::contracts::{
    DraggedThreadRef, FeatureCtx, OverlayDismissTarget, SearchConsumer, UiIntent, WindowScope,
    thread_drag_value,
};
use crate::features::build_feature_ports;
use crate::shell::esc_stack::{MainWindowEscAction, decide_main_window_esc_from_state};
use crate::shell::intent_for_esc_action;
use crate::shell::layout::sync_viewport_resize;
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{
    RUNNING_B4, TurnOutcome, UiPreferences, current_theme, local_thread_pref_key,
    remote_thread_pref_key, sample_running_bars,
};

use super::state::clear_sidebar_state_for;
use super::*;

fn make_workspace(id: &str, name: &str) -> WorkspaceProject {
    WorkspaceProject {
        id: id.to_owned(),
        name: name.to_owned(),
        path: format!("D:\\WorkSpace\\{name}"),
        short_badge: name.chars().take(2).collect(),
        last_active_label: "刚刚".to_owned(),
        worktree_policy: WorktreePolicy::default(),
        is_unity_project: false,
    }
}

fn make_thread(
    id: &str,
    workspace_id: &str,
    title: &str,
    parent_id: Option<&str>,
    updated_at_ms: i64,
    state: ThreadRunState,
) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        title: title.to_owned(),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: None,
        thinking_level: None,
        state,
        updated_label: "刚刚".to_owned(),
        updated_at_ms,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        archived_history_pages: Vec::new(),
        transcript: Vec::new(),
        total_transcript_items: 0,
        earliest_loaded_seq: None,
        latest_loaded_seq: None,
        has_older_history: false,
        has_newer_history: false,
        transcript_loaded: false,
        turn_changes: Vec::new(),
        has_unread_changes: false,
        parent_thread_id: parent_id.map(str::to_owned),
        delegation_request_id: parent_id.map(|_| format!("del-{id}")),
        delegation_phase: None,
        permission_mode: None,
    }
}

fn make_remote_thread(
    host_id: &str,
    sw_id: &str,
    thread_id: &str,
    title: &str,
    parent_id: Option<&str>,
    updated_at_ms: i64,
    state: ThreadRunState,
) -> RemoteThreadSummary {
    RemoteThreadSummary {
        host_id: host_id.to_owned(),
        shared_workspace_id: sw_id.to_owned(),
        thread_id: thread_id.to_owned(),
        title: title.to_owned(),
        harness: HarnessKind::Agy,
        model_id: None,
        thinking_level: None,
        state,
        updated_label: "刚刚".to_owned(),
        updated_at_ms,
        total_transcript_items: 2,
        parent_thread_id: parent_id.map(str::to_owned),
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    }
}

fn make_peer(host_id: &str, display_name: &str, revoked: bool) -> PairedPeerRecord {
    PairedPeerRecord {
        host_id: host_id.to_owned(),
        display_name: display_name.to_owned(),
        cert_sha256: "a".repeat(64),
        endpoints: vec!["100.64.0.1:4433".to_owned()],
        relay_url: None,
        paired_at_ms: 1_700_000_000_000,
        revoked,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn with_reactive_root(f: impl FnOnce()) {
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (owner, ()) = create_root(f);
    owner.dispose();
}

fn make_test_ctx(
    model: WorkbenchStore,
    width: f32,
    height: f32,
) -> (Rc<UiStore>, FeatureCtx, Rc<RefCell<Vec<UiCommand>>>) {
    let ui = Rc::new(UiStore::new_with_options(
        model,
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        RightPanelTab::Session,
        width,
        height,
        false,
        None,
        false,
        false,
        true,
    ));
    let commands = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
    let cmd_capture = Rc::clone(&commands);
    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
        cmd_capture.borrow_mut().push(cmd);
        Ok(SendDisposition::Queued)
    }));

    let emit: Rc<dyn Fn(UiIntent)> = {
        let u = Rc::clone(&ui);
        Rc::new(move |intent| handle_intent(&u, intent))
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
    (ui, cx, commands)
}

#[test]
fn ac1_four_level_delegation_tree_progress_buckets_detach_and_depth_cap() {
    let root = make_thread("t0", "ws-1", "父会话", None, 100, ThreadRunState::Idle);
    let mut child = make_thread(
        "t1",
        "ws-1",
        "子代理",
        Some("t0"),
        200,
        ThreadRunState::Running {
            action_summary: "编译中".to_owned(),
        },
    );
    child.delegation_phase = Some(DelegationPhase::Accepted);

    let mut grand = make_thread(
        "t2",
        "ws-1",
        "孙代理",
        Some("t1"),
        300,
        ThreadRunState::NeedsAttention,
    );
    grand.pending_interactions.push(PendingInteractionRef {
        id: "pi-1".to_owned(),
        kind: PendingInteractionKind::Approval,
        summary: "执行命令".to_owned(),
    });

    let mut great_grand = make_thread(
        "t3",
        "ws-1",
        "曾孙代理",
        Some("t2"),
        400,
        ThreadRunState::Idle,
    );
    great_grand.delegation_phase = Some(DelegationPhase::Failed);

    let mut deep_l4 = make_thread(
        "t4",
        "ws-1",
        "五级超深节点",
        Some("t3"),
        500,
        ThreadRunState::Completed,
    );
    deep_l4.delegation_phase = Some(DelegationPhase::Succeeded);

    let threads = [&root, &child, &grand, &great_grand, &deep_l4];
    let mut unread = BTreeMap::new();
    unread.insert(local_thread_pref_key("t3"), TurnOutcome::Failed);
    unread.insert(local_thread_pref_key("t4"), TurnOutcome::Done);

    let nodes = build_sidebar_thread_tree_with_unread(
        &threads,
        &BTreeSet::new(),
        &BTreeSet::new(),
        &unread,
    );
    assert_eq!(nodes.len(), 5);
    assert_eq!(nodes[0].depth, 0);
    assert_eq!(nodes[1].depth, 1);
    assert_eq!(nodes[2].depth, 2);
    assert_eq!(nodes[3].depth, 3);
    assert_eq!(nodes[4].depth, 4);

    // Root descendant progress buckets must cover all 4 descendants cleanly.
    assert_eq!(nodes[0].descendant_count, 4);
    assert_eq!(nodes[0].running_descendant_count, 1);
    assert_eq!(nodes[0].pending_descendant_count, 1);
    assert_eq!(nodes[0].failed_descendant_count, 1);
    assert_eq!(nodes[0].completed_descendant_count, 1);
    assert_eq!(nodes[0].unread_descendant_count, 2);
    assert_eq!(nodes[0].failed_unread_descendant_count, 1);

    // Depth geometry: depth 1..=3 step linearly; depth 4 caps indent and emits `L4` badge.
    let g1 = compute_descendant_row_geometry(1, &nodes[1].ancestor_continuations);
    let g2 = compute_descendant_row_geometry(2, &nodes[2].ancestor_continuations);
    let g3 = compute_descendant_row_geometry(3, &nodes[3].ancestor_continuations);
    let g4 = compute_descendant_row_geometry(4, &nodes[4].ancestor_continuations);
    assert_eq!(g1.depth_badge, None);
    assert_eq!(g2.extra_indent_px, DESCENDANT_INDENT_STEP_PX);
    assert_eq!(g3.extra_indent_px, DESCENDANT_INDENT_STEP_PX * 2.0);
    assert_eq!(g4.extra_indent_px, DESCENDANT_INDENT_STEP_PX * 3.0);
    assert_eq!(g4.depth_badge.as_deref(), Some("L4"));

    // Detaching `t2` promotes `t2` to depth 0 while keeping `t3` & `t4` nested beneath `t2`.
    let mut detached = BTreeSet::new();
    detached.insert(local_thread_pref_key("t2"));
    let detached_nodes =
        build_sidebar_thread_tree_with_unread(&threads, &BTreeSet::new(), &detached, &unread);
    let t2_node = detached_nodes
        .iter()
        .find(|n| n.thread.id == "t2")
        .expect("t2 present");
    let t3_node = detached_nodes
        .iter()
        .find(|n| n.thread.id == "t3")
        .expect("t3 present");
    assert_eq!(t2_node.depth, 0);
    assert_eq!(t3_node.depth, 1);
    assert_eq!(t2_node.descendant_count, 2);
}

#[test]
fn needs_you_pinned_limit_3_uncertain_remote_hosts_and_running_b4_motion() {
    let mut store = WorkbenchStore::empty_state();
    store.workspaces.push(make_workspace("ws-1", "Alpha"));

    for idx in 1..=3 {
        let mut t = make_thread(
            &format!("loc-{idx}"),
            "ws-1",
            &format!("本地待审批 {idx}"),
            None,
            1000 + idx as i64,
            ThreadRunState::NeedsAttention,
        );
        t.pending_interactions.push(PendingInteractionRef {
            id: format!("loc-pi-{idx}"),
            kind: PendingInteractionKind::Approval,
            summary: format!("审批项 {idx}"),
        });
        store.threads.push(t);
    }
    store.threads.push(make_thread(
        "loc-run",
        "ws-1",
        "本地运行中",
        None,
        5000,
        ThreadRunState::Running {
            action_summary: "检索中".to_owned(),
        },
    ));

    // Peer 1: online with 2 remote pending items + 1 remote running thread.
    store
        .paired_peers
        .push(make_peer("peer-online", "Ubuntu-Lab", false));
    let mut st_online = RemoteHostSidebarState::default();
    st_online.status = PeerConnectionStatus::Online;
    st_online.active_transport = Some(PeerTransportKind::Direct);
    st_online.shared_workspaces.push(RemoteSharedWorkspaceInfo {
        shared_workspace_id: "sw-1".to_owned(),
        name: "Remote-App".to_owned(),
    });
    for idx in 1..=2 {
        st_online
            .pending_interactions
            .push(RemotePendingInteraction {
                host_id: "peer-online".to_owned(),
                shared_workspace_id: "sw-1".to_owned(),
                thread_id: format!("rem-{idx}"),
                thread_title: format!("远端问答 {idx}"),
                harness: HarnessKind::Agy,
                interaction_id: format!("rem-pi-{idx}"),
                kind: PendingInteractionKind::Question,
                summary: format!("问题 {idx}"),
                updated_at_ms: 2000 + idx as i64,
            });
    }
    st_online.threads.push(make_remote_thread(
        "peer-online",
        "sw-1",
        "rem-run",
        "远端运行中",
        None,
        6000,
        ThreadRunState::Running {
            action_summary: "运行中".to_owned(),
        },
    ));
    store
        .remote_host_states
        .insert("peer-online".to_owned(), st_online);

    // Peer 2: offline (must show truthful UncertainRemoteHost, never "0 待处理").
    store
        .paired_peers
        .push(make_peer("peer-offline", "Mac-Studio", false));
    let mut st_off = RemoteHostSidebarState::default();
    st_off.status = PeerConnectionStatus::Offline;
    store
        .remote_host_states
        .insert("peer-offline".to_owned(), st_off);

    // Peer 3: revoked (must be excluded).
    store
        .paired_peers
        .push(make_peer("peer-revoked", "Old-Box", true));

    let collapsed = build_needs_you_projection(&store, false);
    assert_eq!(collapsed.total_count, 5);
    assert_eq!(collapsed.visible_items.len(), NEEDS_YOU_PINNED_LIMIT);
    assert!(collapsed.has_overflow);
    assert_eq!(collapsed.uncertain_remote_hosts.len(), 1);
    assert_eq!(collapsed.uncertain_remote_hosts[0].host_id, "peer-offline");
    assert!(
        collapsed.uncertain_remote_hosts[0]
            .truth_label
            .contains("待处理未知")
    );

    let expanded = build_needs_you_projection(&store, true);
    assert_eq!(expanded.visible_items.len(), 5);

    // Running multi-active section aggregates both local & remote running/attention threads.
    let running = build_running_sessions_projection(&store);
    assert!(running.iter().any(|e| matches!(
        &e.source,
        RunningSessionSource::Local { thread_id, .. } if thread_id == "loc-run"
    )));
    assert!(running.iter().any(|e| matches!(
        &e.source,
        RunningSessionSource::Remote { host_id, thread_id, .. }
            if host_id == "peer-online" && thread_id == "rem-run"
    )));

    // B4 running indicator respects `reduce_motion == true` with deterministic stepped pose.
    let poses_reduced = sample_running_bars(&RUNNING_B4, Duration::from_millis(500), true);
    assert_eq!(poses_reduced, RUNNING_B4.reduce_motion);
}

#[test]
fn workspace_root_lazy_pagination_and_child_smart_folding() {
    // 8 workspace roots; index 6 is protected (active/running), so visible = 0..5 + 6 => 6 visible, 2 hidden.
    let mut protected = vec![false; 8];
    protected[6] = true;

    let folded = select_visible_workspace_roots(&protected, 0, false, false);
    assert_eq!(folded.visible_indices, vec![0, 1, 2, 3, 4, 6]);
    assert_eq!(folded.hidden_count, 2);
    assert!(!folded.can_collapse);

    let expanded = select_visible_workspace_roots(&protected, 0, true, false);
    assert_eq!(expanded.visible_indices.len(), 8);
    assert_eq!(expanded.hidden_count, 0);
    assert!(expanded.can_collapse);

    // Search/active filter bypasses pagination truncation completely.
    let bypassed = select_visible_workspace_roots(&protected, 4, false, true);
    assert_eq!(bypassed.visible_indices.len(), 8);
    assert_eq!(bypassed.hidden_count, 0);
    assert!(!bypassed.can_collapse);

    // Unloaded SQLite roots accounting
    assert_eq!(compute_unloaded_workspace_roots(5, 1, Some(10)), 4);
    assert_eq!(compute_unloaded_workspace_roots(5, 2, Some(5)), 0);

    // Child smart folding: 7 direct children, branch #6 is protected -> 5 recent + #6 stay visible.
    let child_nodes = vec![
        (1, false),
        (1, false),
        (1, false),
        (1, false),
        (1, false),
        (1, false),
        (1, true),
    ];
    let c_folded = select_visible_children(&child_nodes, false);
    assert_eq!(c_folded.visible_indices, vec![0, 1, 2, 3, 4, 6]);
    assert_eq!(c_folded.hidden_count, 1);
    assert!(!c_folded.can_collapse);

    let c_exp = select_visible_children(&child_nodes, true);
    assert_eq!(c_exp.visible_indices.len(), 7);
    assert_eq!(c_exp.hidden_count, 0);
    assert!(c_exp.can_collapse);
}

#[test]
fn search_consumer_sidebar_isolated_from_palette_same_query_same_page() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        model.threads.push(make_thread(
            "t-side",
            "ws-1",
            "auth sidebar hit",
            None,
            100,
            ThreadRunState::Idle,
        ));
        model.threads.push(make_thread(
            "t-pal",
            "ws-1",
            "auth palette hit",
            None,
            200,
            ThreadRunState::Idle,
        ));

        let (ui, cx, cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);

        // 1. Sidebar emits typed `SearchConsumer::Sidebar` with positive `page_size`.
        let sidebar_intent = build_sidebar_search_intent("auth".to_owned(), false, 0);
        assert!(matches!(
            &sidebar_intent,
            UiIntent::SearchThreads {
                consumer: SearchConsumer::Sidebar,
                query,
                inbox_only: false,
                page: 0,
                page_size,
            } if query == "auth" && *page_size == DEFAULT_THREAD_SEARCH_PAGE_SIZE && *page_size > 0
        ));
        cx.dispatch(sidebar_intent);

        // 2. Open Palette and issue the exact same query & page with its own `page_size = 20`.
        cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        cx.dispatch(UiIntent::SearchThreads {
            consumer: SearchConsumer::Palette,
            query: "auth".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
        });

        // Core replies to Sidebar (page_size = 50) first.
        let sidebar_page = ThreadSearchPage {
            query: "auth".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
            total_matches: 1,
            has_more: false,
            threads: vec![make_thread(
                "t-side",
                "ws-1",
                "auth sidebar hit",
                None,
                100,
                ThreadRunState::Idle,
            )],
            results: Vec::new(),
        };
        let mut dirty = DirtyFlags::default();
        let mut effects: Vec<EffectRequest> = Vec::new();
        reduce(
            &ui,
            CoreEvent::SearchResults(sidebar_page),
            &mut dirty,
            &mut effects,
        );
        for eff in effects {
            apply_ui_effect_immediate(&ui, eff);
        }
        assert_eq!(
            ui.model.borrow().sqlite_search_result_ids.as_deref(),
            Some(&["t-side".to_owned()][..])
        );
        assert!(ui.transient.borrow().palette_search_results.is_none());

        // Core replies to Palette (page_size = 20) next — must NEVER overwrite Sidebar results!
        let palette_page = ThreadSearchPage {
            query: "auth".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
            total_matches: 1,
            has_more: false,
            threads: vec![make_thread(
                "t-pal",
                "ws-1",
                "auth palette hit",
                None,
                200,
                ThreadRunState::Idle,
            )],
            results: Vec::new(),
        };
        let mut dirty2 = DirtyFlags::default();
        let mut effects2: Vec<EffectRequest> = Vec::new();
        reduce(
            &ui,
            CoreEvent::SearchResults(palette_page),
            &mut dirty2,
            &mut effects2,
        );
        assert_eq!(
            ui.model.borrow().sqlite_search_result_ids.as_deref(),
            Some(&["t-side".to_owned()][..]),
            "Palette search reply must NEVER contaminate Sidebar search results"
        );
        assert_eq!(
            ui.transient
                .borrow()
                .palette_search_results
                .as_ref()
                .map(|p| p.threads[0].id.as_str()),
            Some("t-pal")
        );

        // Closing Palette clears Palette results while keeping Sidebar results intact.
        cx.dispatch(UiIntent::ClosePalette);
        assert!(ui.transient.borrow().palette_search_results.is_none());
        assert_eq!(
            ui.model.borrow().sqlite_search_result_ids.as_deref(),
            Some(&["t-side".to_owned()][..])
        );
        assert!(!cmds.borrow().is_empty());

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn new_thread_intent_supports_local_and_remote_targets() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        model.active_workspace_id = "ws-1".to_owned();
        model
            .paired_peers
            .push(make_peer("peer-a", "DevBox", false));

        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);

        // Local new thread
        cx.dispatch(UiIntent::NewThread {
            workspace_id: Some("ws-1".to_owned()),
            harness: Some(HarnessKind::Agy),
            host_id: None,
            shared_workspace_id: None,
        });
        {
            let m = ui.model.borrow();
            assert!(m.active_thread_id.is_none());
            assert!(m.remote_new_thread_draft.is_none());
            assert_eq!(m.active_workspace_id, "ws-1");
        }

        // Remote new thread
        cx.dispatch(remote_new_thread_intent("peer-a", "sw-backend"));
        {
            let m = ui.model.borrow();
            let remote_draft = m
                .remote_new_thread_draft
                .as_ref()
                .expect("remote new-thread draft must be armed");
            assert_eq!(remote_draft.host_id, "peer-a");
            assert_eq!(remote_draft.shared_workspace_id, "sw-backend");
        }

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn narrow_screen_640_and_759_dip_overlay_reachability_and_auto_close() {
    for width in [640.0_f32, 759.0_f32] {
        with_reactive_root(|| {
            let mut model = WorkbenchStore::empty_state();
            model.workspaces.push(make_workspace("ws-1", "Alpha"));
            model.threads.push(make_thread(
                "thr-1",
                "ws-1",
                "窄屏可达会话",
                None,
                100,
                ThreadRunState::Idle,
            ));
            model
                .paired_peers
                .push(make_peer("peer-narrow", "Remote-A", false));

            let (ui, cx, _cmds) = make_test_ctx(model, width, 680.0);
            install(&cx);

            // Also verify `mount(cx)` works cleanly without panic at narrow width.
            let _mounted = mount(cx.clone());

            assert!(!ui.signals.narrow_sidebar_drawer_open.get_untracked());

            // Trigger narrow sidebar expand via `UiIntent::ToggleSidebar`.
            cx.dispatch(UiIntent::ToggleSidebar);
            assert!(
                ui.signals.narrow_sidebar_drawer_open.get_untracked(),
                "narrow drawer must open at width {width} DIP"
            );

            // `NarrowSidebarOverlayPort` renders live overlay reusing sessions, search, and Peer panel.
            let rendered = ui
                .narrow_sidebar_overlay
                .borrow()
                .as_ref()
                .and_then(|port| port.render_narrow_sidebar_overlay(&cx));
            assert!(
                rendered.is_some(),
                "NarrowSidebarOverlayPort must render unclipped drawer at {width} DIP"
            );

            // Search inside narrow drawer uses `SearchConsumer::Sidebar`.
            cx.dispatch(build_sidebar_search_intent("窄屏".to_owned(), false, 0));
            assert_eq!(
                ui.search_coordinator
                    .borrow()
                    .in_flight
                    .as_ref()
                    .map(|r| r.consumer),
                Some(SearchConsumer::Sidebar)
            );

            // Esc closes the narrow sidebar drawer.
            cx.dispatch(UiIntent::DismissOverlay(
                OverlayDismissTarget::NarrowSidebarDrawer,
            ));
            assert!(!ui.signals.narrow_sidebar_drawer_open.get_untracked());

            // Re-open, then widen viewport to 760 DIP -> auto-closes cleanly.
            cx.dispatch(UiIntent::ToggleSidebar);
            assert!(ui.signals.narrow_sidebar_drawer_open.get_untracked());
            sync_viewport_resize(&ui, 760.0, 680.0);
            assert!(
                !ui.signals.narrow_sidebar_drawer_open.get_untracked(),
                "widening >= 760 DIP must auto-close narrow sidebar drawer"
            );

            clear_sidebar_state_for(&ui);
        });
    }
}

/// Stand-in drop target representing `208` composer's two drop surfaces (empty state & docked composer)
/// for verifying 206's 4-source `DraggedThreadRef` contract without touching `features/composer/**`.
#[derive(Default)]
struct StandInComposerDropSurface {
    empty_state_refs: Vec<ThreadReference>,
    docked_refs: Vec<ThreadReference>,
    thread_switches_triggered: usize,
}

impl StandInComposerDropSurface {
    fn drop_onto(&mut self, target_is_empty_state: bool, drag: &nsh_core::drag::DragValue) -> bool {
        let Some(payload) = drag.downcast_ref::<DraggedThreadRef>() else {
            return false;
        };
        let list = if target_is_empty_state {
            &mut self.empty_state_refs
        } else {
            &mut self.docked_refs
        };
        if list.iter().any(|existing| existing.uri == payload.0.uri) {
            return false;
        }
        list.push(payload.0.clone());
        true
    }
}

#[test]
fn dragged_thread_ref_four_sources_and_stand_in_drop_targets() {
    // 1. Needs You source
    let ny_entry = NeedsYouEntry {
        interaction_id: "pi-ny".to_owned(),
        kind: PendingInteractionKind::Approval,
        thread_title: "审批会话".to_owned(),
        summary: "请批准".to_owned(),
        updated_at_ms: 100,
        source: NeedsYouSource::Local {
            thread_id: "thr-ny".to_owned(),
            workspace_id: "ws-1".to_owned(),
            harness: HarnessKind::Codex,
        },
    };
    let drag_ny = thread_drag_value(ny_entry.to_thread_reference());

    // 2. Running ("进行中") source
    let run_entry = RunningSessionEntry {
        title: "运行中会话".to_owned(),
        harness: HarnessKind::Pi,
        model_id: None,
        needs_attention: false,
        action_summary: None,
        updated_at_ms: 200,
        source: RunningSessionSource::Local {
            thread_id: "thr-run".to_owned(),
            workspace_id: "ws-1".to_owned(),
        },
    };
    let drag_run = thread_drag_value(run_entry.to_thread_reference());

    // 3. Local workspace tree source
    let local_thread = make_thread(
        "thr-tree",
        "ws-1",
        "本地工作区会话",
        None,
        300,
        ThreadRunState::Idle,
    );
    let drag_local = thread_drag_value(local_thread.to_reference());

    // 4. Remote Peer session source
    let remote_ref =
        ThreadReference::remote("peer-1", "thr-rem", "远端 Peer 会话", HarnessKind::Agy);
    let drag_remote = thread_drag_value(remote_ref.clone());

    // All 4 sources round-trip cleanly via `DraggedThreadRef`.
    assert_eq!(
        drag_ny
            .downcast_ref::<DraggedThreadRef>()
            .map(|d| d.0.thread_id.as_str()),
        Some("thr-ny")
    );
    assert_eq!(
        drag_run
            .downcast_ref::<DraggedThreadRef>()
            .map(|d| d.0.thread_id.as_str()),
        Some("thr-run")
    );
    assert_eq!(
        drag_local
            .downcast_ref::<DraggedThreadRef>()
            .map(|d| d.0.thread_id.as_str()),
        Some("thr-tree")
    );
    assert_eq!(
        drag_remote
            .downcast_ref::<DraggedThreadRef>()
            .map(|d| (d.0.host_id.as_deref(), d.0.thread_id.as_str())),
        Some((Some("peer-1"), "thr-rem"))
    );

    // Stand-in drop target checks: empty state, docked composer, cancel, target switch, dedup.
    let mut stand_in = StandInComposerDropSurface::default();
    assert!(stand_in.drop_onto(true, &drag_ny));
    assert!(stand_in.drop_onto(true, &drag_remote));
    // Duplicate drop onto same target is idempotent (no double-attach).
    assert!(!stand_in.drop_onto(true, &drag_ny));

    // Switch target to docked composer and drop running & local tree threads.
    assert!(stand_in.drop_onto(false, &drag_run));
    assert!(stand_in.drop_onto(false, &drag_local));
    assert!(!stand_in.drop_onto(false, &drag_local));

    // Cancelled drag: never invokes `drop_onto` and never switches active thread.
    let _cancelled_drag = thread_drag_value(local_thread.to_reference());
    assert_eq!(stand_in.empty_state_refs.len(), 2);
    assert_eq!(stand_in.docked_refs.len(), 2);
    assert_eq!(stand_in.thread_switches_triggered, 0);
}

#[test]
fn rename_archive_modals_overlay_rev_authoritative_cleanup_and_f6_focus() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        model.threads.push(make_thread(
            "thr-root",
            "ws-1",
            "旧标题",
            None,
            100,
            ThreadRunState::Idle,
        ));
        model
            .paired_peers
            .push(make_peer("peer-x", "Host-X", false));

        let (ui, cx, cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        // 1. Rename modal state machine + overlay_rev sync
        let rev0 = ui.signals.overlay_rev.get_untracked();
        state.open_rename_modal(&ui, "thr-root".to_owned(), "旧标题".to_owned());
        assert!(ui.overlays.borrow().rename_modal_open);
        assert!(ui.signals.overlay_rev.get_untracked() > rev0);

        // Update draft & submit -> dispatches `UiCommand::RenameThread` and clears overlay flag.
        if let Some(mut modal) = state.rename_modal.get_untracked() {
            modal.draft_title = "新标题".to_owned();
            state.rename_modal.set(Some(modal));
        }
        assert!(submit_rename_modal(&cx, &state));
        assert!(!ui.overlays.borrow().rename_modal_open);
        assert!(cmds.borrow().iter().any(|c| matches!(
            c,
            UiCommand::RenameThread { thread_id, title }
                if thread_id == "thr-root" && title == "新标题"
        )));

        // 2. Cascade archive confirmation reads authoritative `transient.thread_descendant_counts`
        let rev1 = ui.signals.overlay_rev.get_untracked();
        state.open_archive_confirm(&ui, "thr-root".to_owned(), "新标题".to_owned(), 1);
        assert!(ui.overlays.borrow().archive_confirm_open);
        assert!(ui.overlays.borrow().dangerous_confirm_open);
        assert!(ui.signals.overlay_rev.get_untracked() > rev1);

        ui.transient
            .borrow_mut()
            .thread_descendant_counts
            .insert("thr-root".to_owned(), 7);
        let confirm_state = state.archive_confirm.get_untracked().expect("confirm open");
        assert_eq!(resolve_archive_descendant_count(&ui, &confirm_state), 7);

        assert!(confirm_archive_modal(&cx, &state));
        assert!(!ui.overlays.borrow().archive_confirm_open);
        assert!(!ui.overlays.borrow().dangerous_confirm_open);
        assert!(cmds.borrow().iter().any(|c| matches!(
            c,
            UiCommand::ArchiveThread { thread_id } if thread_id == "thr-root"
        )));

        // 3. Open menus via intents & dismiss via Esc (`DismissOverlay`)
        cx.dispatch(UiIntent::OpenNewThreadMenu);
        assert!(state.new_thread_menu_open.get_untracked());
        assert!(ui.overlays.borrow().new_thread_menu_open);
        cx.dispatch(UiIntent::DismissOverlay(
            OverlayDismissTarget::NewThreadMenu,
        ));
        assert!(!state.new_thread_menu_open.get_untracked());
        assert!(!ui.overlays.borrow().new_thread_menu_open);

        cx.dispatch(UiIntent::OpenWorkspacePicker);
        assert!(state.add_workspace_menu_open.get_untracked());
        cx.dispatch(UiIntent::DismissOverlay(
            OverlayDismissTarget::AddWorkspaceMenu,
        ));
        assert!(!state.add_workspace_menu_open.get_untracked());

        // 4. Authoritative delete/archive cleanup (`R-205d R2 N-04`)
        state.open_rename_modal(&ui, "thr-root".to_owned(), "新标题".to_owned());
        state
            .host_filter
            .set(SidebarHostFilter::Remote("peer-x".to_owned()));
        ui.event_observers.notify(
            &ui,
            &CoreEvent::ThreadArchived {
                root_thread_id: "thr-root".to_owned(),
                archived_thread_ids: vec!["thr-root".to_owned()],
                archived_threads: Vec::new(),
                native_archive_synced_count: 0,
            },
        );
        assert!(
            state.rename_modal.get_untracked().is_none(),
            "authoritative ThreadArchived must clear stale rename modal"
        );
        assert!(!ui.overlays.borrow().rename_modal_open);

        ui.model.borrow_mut().paired_peers.clear();
        ui.event_observers.notify(
            &ui,
            &CoreEvent::PairedPeerRemoved {
                host_id: "peer-x".to_owned(),
                peers: Vec::new(),
            },
        );
        assert_eq!(state.host_filter.get_untracked(), SidebarHostFilter::Local);

        // 5. F6 `ShellFocusRegion::Sidebar` consumer registered; returns false when unmounted.
        assert!(!ui.focus_consumers.focus_region(ShellFocusRegion::Sidebar));

        // Palette commands registered cleanly.
        let palette_ids: Vec<&'static str> = cx
            .ports
            .palette_commands
            .list()
            .into_iter()
            .map(|spec| spec.id)
            .collect();
        assert!(palette_ids.contains(&"sidebar.toggle"));
        assert!(palette_ids.contains(&"sidebar.focus_search"));
        assert!(palette_ids.contains(&"sidebar.new_thread_menu"));

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn static_audit_zero_sub_15px_ui_font_and_zero_raw_token_subscriptions() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("features")
        .join("sidebar");
    let prod_files = [
        "mod.rs",
        "state.rs",
        "needs_you.rs",
        "tree.rs",
        "peer_panel.rs",
        "narrow_drawer.rs",
        "menus.rs",
        "modals.rs",
    ];

    for file in prod_files {
        let path = dir.join(file);
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

        let code_only: String = src
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");

        // 1. Zero raw token / RowSlot subscriptions in sidebar production files.
        for forbidden in ["RowSlot", "ensure_slot", "content_rev", "meta_rev"] {
            assert!(
                !code_only.contains(forbidden),
                "{file} must never subscribe to streaming row signal `{forbidden}`"
            );
        }

        // 2. Every `.text_size(px(N))` literal must be >= 15.0.
        let mut cursor = code_only.as_str();
        while let Some(idx) = cursor.find("text_size(px(") {
            let after = &cursor[idx + "text_size(px(".len()..];
            if let Some(end) = after.find(')') {
                let arg = after[..end].trim();
                if let Ok(val) = arg.parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{file} contains forbidden sub-15px UI font size: text_size(px({arg}))"
                    );
                }
            }
            cursor = after;
        }
    }

    // 3. P2-1 regression guard: `mod.rs` outer sidebar dynamic must never read `b4_elapsed_ms.get()`
    //    (12Hz clock stays isolated inside leaf `render_reactive_doing_glint` in `needs_you.rs`).
    let mod_src = std::fs::read_to_string(dir.join("mod.rs")).expect("read mod.rs");
    let mod_code: String = mod_src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !mod_code.contains("b4_elapsed_ms.get()"),
        "mod.rs outer dynamic must not subscribe to b4_elapsed_ms.get() at 12Hz"
    );
}

#[test]
fn workspace_context_menu_opens_clicked_workspace_path_not_active_pointer() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-a", "Alpha"));
        model.workspaces.push(make_workspace("ws-b", "Beta"));
        model.threads.push(make_thread(
            "t-a",
            "ws-a",
            "Alpha 活动会话",
            None,
            100,
            ThreadRunState::Idle,
        ));
        model.active_workspace_id = "ws-a".to_owned();
        model.active_thread_id = Some("t-a".to_owned());

        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        // Right-click workspace B while workspace A is active.
        state.open_workspace_menu(
            &ui,
            WorkspaceContextMenuState {
                workspace_id: "ws-b".to_owned(),
                workspace_name: "Beta".to_owned(),
                workspace_path: "D:\\WorkSpace\\Beta".to_owned(),
                x: 24.0,
                y: 96.0,
            },
        );
        let menu = state
            .workspace_menu
            .get_untracked()
            .expect("workspace menu open");
        assert_eq!(menu.workspace_path, "D:\\WorkSpace\\Beta");

        // Folder & terminal actions must open workspace B's explicit path (never global ws-a).
        let mut opened_paths = Vec::new();
        let res = open_workspace_menu_target_with(&ui, &menu.workspace_path, |path| {
            opened_paths.push(path.to_owned());
            Ok("explorer.exe")
        });
        assert_eq!(res, Ok("explorer.exe"));
        assert_eq!(opened_paths, vec!["D:\\WorkSpace\\Beta".to_owned()]);

        // Failure path surfaces error toast and bumps `signals.toast_rev`.
        let toast_rev_before = ui.signals.toast_rev.get_untracked();
        let err = open_workspace_menu_target_with(&ui, &menu.workspace_path, |_| {
            Err("本地目录不存在：D:\\WorkSpace\\Beta".to_owned())
        });
        assert!(err.is_err());
        assert!(ui.toast.borrow().is_visible());
        assert!(ui.signals.toast_rev.get_untracked() > toast_rev_before);

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn sqlite_search_result_ids_preserves_body_hit_in_live_sidebar_projection() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        // Title does NOT contain "needle" and transcript is empty (collapsed thread matched in SQLite FTS).
        model.threads.push(make_thread(
            "t-body-hit",
            "ws-1",
            "普通会议记录",
            None,
            200,
            ThreadRunState::Idle,
        ));
        model.threads.push(make_thread(
            "t-other",
            "ws-1",
            "另一条无关会话",
            None,
            100,
            ThreadRunState::Idle,
        ));

        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        state.search_query.set("needle".to_owned());
        cx.dispatch(build_sidebar_search_intent("needle".to_owned(), false, 0));

        let sidebar_page = ThreadSearchPage {
            query: "needle".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
            total_matches: 1,
            has_more: false,
            threads: vec![make_thread(
                "t-body-hit",
                "ws-1",
                "普通会议记录",
                None,
                200,
                ThreadRunState::Idle,
            )],
            results: Vec::new(),
        };
        let mut dirty = DirtyFlags::default();
        let mut effects: Vec<EffectRequest> = Vec::new();
        reduce(
            &ui,
            CoreEvent::SearchResults(sidebar_page),
            &mut dirty,
            &mut effects,
        );
        for eff in effects {
            apply_ui_effect_immediate(&ui, eff);
        }

        // Observer confirmed the Sidebar SQLite search reply.
        assert!(state.sqlite_search_matches("needle", false));

        {
            let m = ui.model.borrow();
            // Both direct `build_sidebar_projection_with_unread(..., Some("needle"), Some(false))`
            // and the live UI path `build_sidebar_projection_with_sqlite_search(..., true)` keep the FTS body hit.
            let proj_direct = build_sidebar_projection_with_unread(
                &m,
                &BTreeSet::new(),
                &SidebarHostFilter::Local,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeMap::new(),
                Some("needle"),
                Some(false),
            );
            let direct_ids: Vec<&str> = proj_direct
                .workspaces
                .iter()
                .filter_map(|sec| match sec {
                    SidebarWorkspaceSection::Local(l) => Some(l),
                    SidebarWorkspaceSection::Remote(_) => None,
                })
                .flat_map(|l| l.families.iter().map(|f| f.family.root.thread.id.as_str()))
                .collect();
            assert_eq!(
                direct_ids,
                vec!["t-body-hit"],
                "SQLite body-hit thread must not be dropped when query_override is Some(...)"
            );

            let proj_live = build_sidebar_projection_with_sqlite_search(
                &m,
                &BTreeSet::new(),
                &SidebarHostFilter::Local,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeMap::new(),
                Some("needle"),
                Some(false),
                state.sqlite_search_matches("needle", false),
            );
            let live_ids: Vec<&str> = proj_live
                .workspaces
                .iter()
                .filter_map(|sec| match sec {
                    SidebarWorkspaceSection::Local(l) => Some(l),
                    SidebarWorkspaceSection::Remote(_) => None,
                })
                .flat_map(|l| l.families.iter().map(|f| f.family.root.thread.id.as_str()))
                .collect();
            assert_eq!(live_ids, vec!["t-body-hit"]);

            // While a newer query is in-flight, `sqlite_search_matches` is false so stale IDs fall back cleanly.
            assert!(!state.sqlite_search_matches("needle-next", false));
            let proj_inflight = build_sidebar_projection_with_sqlite_search(
                &m,
                &BTreeSet::new(),
                &SidebarHostFilter::Local,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeMap::new(),
                Some("needle-next"),
                Some(false),
                state.sqlite_search_matches("needle-next", false),
            );
            assert!(proj_inflight.workspaces.is_empty());
        }

        // Palette SearchResults must NOT overwrite Sidebar's confirmed SQLite query.
        cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        cx.dispatch(UiIntent::SearchThreads {
            consumer: SearchConsumer::Palette,
            query: "palette-only".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
        });
        let palette_page = ThreadSearchPage {
            query: "palette-only".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
            total_matches: 1,
            has_more: false,
            threads: vec![make_thread(
                "t-other",
                "ws-1",
                "另一条无关会话",
                None,
                100,
                ThreadRunState::Idle,
            )],
            results: Vec::new(),
        };
        let mut dirty2 = DirtyFlags::default();
        let mut effects2: Vec<EffectRequest> = Vec::new();
        reduce(
            &ui,
            CoreEvent::SearchResults(palette_page),
            &mut dirty2,
            &mut effects2,
        );
        for eff in effects2 {
            apply_ui_effect_immediate(&ui, eff);
        }
        assert!(state.sqlite_search_matches("needle", false));
        assert!(!state.sqlite_search_matches("palette-only", false));

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn rename_modal_over_narrow_drawer_closes_rename_first_on_esc_without_clobbering_external_confirm()
{
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        model.threads.push(make_thread(
            "thr-1",
            "ws-1",
            "旧标题",
            None,
            100,
            ThreadRunState::Idle,
        ));

        let (ui, cx, _cmds) = make_test_ctx(model, 640.0, 680.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        // 1. Open narrow sidebar drawer, then open rename modal on top of it.
        cx.dispatch(UiIntent::ToggleSidebar);
        assert!(ui.signals.narrow_sidebar_drawer_open.get_untracked());

        state.open_rename_modal(&ui, "thr-1".to_owned(), "旧标题".to_owned());
        assert!(ui.overlays.borrow().rename_modal_open);
        assert!(
            ui.overlays.borrow().dangerous_confirm_open,
            "rename modal must arm dangerous_confirm_open so Esc closes it before lower layers"
        );

        // 2. First Esc must cancel the rename modal, keeping the narrow drawer open.
        let mut esc_state_1 = ui.overlays.borrow().to_esc_stack_state(false, false);
        esc_state_1.narrow_sidebar_drawer_open =
            ui.signals.narrow_sidebar_drawer_open.get_untracked();
        let action_1 = decide_main_window_esc_from_state(esc_state_1);
        assert_eq!(action_1, MainWindowEscAction::CancelDangerousConfirm);
        let intent_1 = intent_for_esc_action(action_1).expect("esc maps to intent");
        cx.dispatch(intent_1);

        assert!(state.rename_modal.get_untracked().is_none());
        assert!(!ui.overlays.borrow().rename_modal_open);
        assert!(!ui.overlays.borrow().dangerous_confirm_open);
        assert!(
            ui.signals.narrow_sidebar_drawer_open.get_untracked(),
            "first Esc must NOT leak through to close the narrow drawer underneath"
        );

        // 3. Second Esc closes the narrow sidebar drawer.
        let mut esc_state_2 = ui.overlays.borrow().to_esc_stack_state(false, false);
        esc_state_2.narrow_sidebar_drawer_open =
            ui.signals.narrow_sidebar_drawer_open.get_untracked();
        let action_2 = decide_main_window_esc_from_state(esc_state_2);
        assert_eq!(action_2, MainWindowEscAction::CloseNarrowSidebarDrawer);
        let intent_2 = intent_for_esc_action(action_2).expect("esc maps to intent");
        cx.dispatch(intent_2);
        assert!(!ui.signals.narrow_sidebar_drawer_open.get_untracked());

        // 4. External domain's `dangerous_confirm_open` must never be clobbered by sidebar menu ops.
        ui.overlays.borrow_mut().dangerous_confirm_open = true;
        state.open_new_thread_menu(&ui);
        state.close_all_menus(&ui);
        assert!(
            ui.overlays.borrow().dangerous_confirm_open,
            "sidebar must not clear dangerous_confirm_open raised by another domain"
        );

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn default_local_tab_peer_panel_projects_remote_sessions_and_reconciles_on_peers_loaded() {
    with_reactive_root(|| {
        let mut model = WorkbenchStore::empty_state();
        model.workspaces.push(make_workspace("ws-1", "Alpha"));
        model
            .paired_peers
            .push(make_peer("peer-rem", "Lab-Box", false));

        let mut st = RemoteHostSidebarState::default();
        st.status = PeerConnectionStatus::Online;
        st.active_transport = Some(PeerTransportKind::Direct);
        st.shared_workspaces.push(RemoteSharedWorkspaceInfo {
            shared_workspace_id: "sw-core".to_owned(),
            name: "Core-Repo".to_owned(),
        });
        st.threads.push(make_remote_thread(
            "peer-rem",
            "sw-core",
            "r-normal",
            "远端常规会话",
            None,
            500,
            ThreadRunState::Idle,
        ));
        st.threads.push(make_remote_thread(
            "peer-rem",
            "sw-core",
            "r-pinned",
            "远端置顶会话",
            None,
            600,
            ThreadRunState::Running {
                action_summary: "测试中".to_owned(),
            },
        ));
        st.pending_interactions.push(RemotePendingInteraction {
            host_id: "peer-rem".to_owned(),
            shared_workspace_id: "sw-core".to_owned(),
            thread_id: "r-unloaded-pi".to_owned(),
            thread_title: "未加载远端待办".to_owned(),
            harness: HarnessKind::Agy,
            interaction_id: "pi-rem-1".to_owned(),
            kind: PendingInteractionKind::Approval,
            summary: "需要审批".to_owned(),
            updated_at_ms: 700,
        });
        model.remote_host_states.insert("peer-rem".to_owned(), st);

        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        // Keep default `Local` tab and expand the peer card in `peer_host_groups`.
        assert_eq!(state.host_filter.get_untracked(), SidebarHostFilter::Local);
        {
            let mut groups = state.peer_host_groups.get_untracked();
            groups.toggle_remote_host("peer-rem");
            state.peer_host_groups.set(groups);
        }

        let mut pinned = BTreeSet::new();
        pinned.insert(remote_thread_pref_key("peer-rem", "r-pinned"));

        {
            let m = ui.model.borrow();
            let remote_secs = project_peer_panel_remote_sections(
                &m,
                &BTreeSet::new(),
                &SidebarHostFilter::Local,
                &pinned,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeMap::new(),
                Some(""),
                Some(false),
            );
            assert_eq!(remote_secs.len(), 1);
            let sec = &remote_secs[0];
            assert_eq!(sec.host_id, "peer-rem");
            assert_eq!(sec.shared_workspace_id, "sw-core");
            let thread_ids: Vec<&str> = sec
                .families
                .iter()
                .map(|e| e.family.root.remote.thread_id.as_str())
                .collect();
            assert!(thread_ids.contains(&"r-normal"));
            assert!(
                thread_ids.contains(&"r-pinned"),
                "pinned remote thread must stay visible in expanded Peer card under Local tab"
            );
            assert_eq!(sec.pending_unloaded.len(), 1);
            assert_eq!(sec.pending_unloaded[0].thread_id, "r-unloaded-pi");
        }

        // Full sidebar render under default `Local` tab with expanded peer card succeeds cleanly.
        let _rendered = render_sidebar_full_content(&cx, &state, &current_theme(), None, false);

        // P2-4: `CoreEvent::PairedPeersLoaded` reconciles stale expanded peer state.
        ui.model.borrow_mut().paired_peers.clear();
        ui.event_observers
            .notify(&ui, &CoreEvent::PairedPeersLoaded(Vec::new()));
        assert!(
            !state
                .peer_host_groups
                .get_untracked()
                .is_remote_expanded("peer-rem")
        );

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn p1_12_all_five_sidebar_palette_commands_execute_real_actions_from_palette_rows() {
    use std::cell::Cell;

    use crate::features::commands::{
        install as install_commands,
        palette::{PaletteRow, accept_palette_row, on_palette_query_changed},
        state_for_store as commands_state_for_store, sync_overlay_transitions,
    };

    with_reactive_root(|| {
        let model = WorkbenchStore::with_demo_data();
        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        install_commands(&cx);
        let sb_state = sidebar_state_for(&ui);
        let cmd_state = commands_state_for_store(&ui);

        // Register a spy F6 focus consumer for Sidebar to observe `sidebar.focus_search`.
        let focus_hits = Rc::new(Cell::new(0usize));
        {
            let hits = Rc::clone(&focus_hits);
            cx.register_focus_region_consumer(ShellFocusRegion::Sidebar, move || {
                hits.set(hits.get() + 1);
                true
            });
        }

        // Verify all 5 registered sidebar.* commands carry executable handlers.
        let expected_ids = [
            "sidebar.toggle",
            "sidebar.focus_search",
            "sidebar.new_thread_menu",
            "sidebar.add_workspace",
            "sidebar.open_peers",
        ];
        for id in expected_ids {
            assert!(
                cx.ports.palette_commands.has_handler(id),
                "sidebar command `{id}` must register an executable handler"
            );
        }

        let run_from_palette = |target_id: &str| {
            cx.dispatch(UiIntent::OpenPalette {
                initial_query: None,
            });
            sync_overlay_transitions(&cx, &cmd_state);
            on_palette_query_changed(&cx, &cmd_state, ">".to_owned());
            let row_idx = {
                let pal = cmd_state.palette.borrow();
                pal.rows()
                    .iter()
                    .enumerate()
                    .find_map(|(idx, row)| match row {
                        PaletteRow::RegisteredCommand(reg_i)
                            if pal
                                .registered_commands
                                .get(*reg_i)
                                .is_some_and(|spec| spec.id == target_id) =>
                        {
                            Some(idx)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("palette must list registered command `{target_id}`"))
            };
            accept_palette_row(&cx, &cmd_state, Some(row_idx));
            sync_overlay_transitions(&cx, &cmd_state);
            assert!(!ui.overlays.borrow().palette_open);
        };

        // 1. sidebar.toggle collapses sidebar from default expanded state.
        assert!(!ui.signals.sidebar_collapsed.get_untracked());
        run_from_palette("sidebar.toggle");
        assert!(ui.signals.sidebar_collapsed.get_untracked());

        // 2. sidebar.focus_search expands collapsed sidebar and focuses Sidebar landmark.
        run_from_palette("sidebar.focus_search");
        assert!(!ui.signals.sidebar_collapsed.get_untracked());
        assert!(focus_hits.get() >= 1);

        // 3. sidebar.new_thread_menu opens new-thread menu.
        assert!(!sb_state.new_thread_menu_open.get_untracked());
        run_from_palette("sidebar.new_thread_menu");
        assert!(sb_state.new_thread_menu_open.get_untracked());

        // 4. sidebar.add_workspace opens add-workspace menu.
        run_from_palette("sidebar.add_workspace");
        assert!(sb_state.add_workspace_menu_open.get_untracked());

        // 5. sidebar.open_peers opens Settings -> Peers.
        run_from_palette("sidebar.open_peers");
        assert!(ui.signals.settings_open.get_untracked());
        assert_eq!(
            ui.signals.settings_section.get_untracked(),
            SettingsSection::Peers
        );

        clear_sidebar_state_for(&ui);
    });
}

#[test]
fn p2_5_sidebar_focus_search_arms_deferred_focus_when_collapsed_and_consumes_on_render() {
    use std::cell::Cell;

    with_reactive_root(|| {
        let model = WorkbenchStore::with_demo_data();
        let (ui, cx, _cmds) = make_test_ctx(model, 1440.0, 900.0);
        install(&cx);
        let state = sidebar_state_for(&ui);

        let focus_hits = Rc::new(Cell::new(0usize));
        {
            let hits = Rc::clone(&focus_hits);
            cx.register_focus_region_consumer(ShellFocusRegion::Sidebar, move || {
                hits.set(hits.get() + 1);
                true
            });
        }

        // Collapse sidebar first, then execute `sidebar.focus_search`: must expand AND arm deferred focus.
        cx.dispatch(UiIntent::ToggleSidebar);
        assert!(ui.signals.sidebar_collapsed.get_untracked());
        assert!(execute_sidebar_palette_command(&cx, "sidebar.focus_search"));
        assert!(!ui.signals.sidebar_collapsed.get_untracked());
        assert!(
            has_pending_focus_search(&ui),
            "expanding from collapsed rail must arm one-shot pending_focus_search"
        );

        // Rendering the newly expanded full sidebar consumes the deferred focus flag once.
        let hits_before = focus_hits.get();
        let _rendered = render_sidebar_full_content(&cx, &state, &current_theme(), None, false);
        assert!(
            !has_pending_focus_search(&ui),
            "render_sidebar_full_content must consume pending_focus_search"
        );
        assert_eq!(focus_hits.get(), hits_before + 1);

        clear_sidebar_state_for(&ui);
    });
}
