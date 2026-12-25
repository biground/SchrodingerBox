//! Comprehensive unit tests for `WO-213` (`features/commands/**`).
//!
//! Covers:
//! 1. Five-domain aggregation & `PaletteCommandRegistry` consumption + deduplication + dispatch.
//! 2. `SearchConsumer::Palette` isolation, stale generation invalidation on query change /
//!    close / reopen, pagination (`LoadMoreThreads`), and Sidebar non-interference.
//! 3. Fuzzy matching ranking, UTF-8 highlight spans, keyboard `Up`/`Down`/`Enter`/`Tab` navigation,
//!    IME `is_composing` pass-through, and `>` command mode interception.
//! 4. Local session importer filtering (engine + Windows/Unix workspace path + keyword),
//!    multi-select / select-all, duplicate protection, state transitions, and archived thread guard.
//! 5. `overlay_rev` & `store.overlays` synchronization + parent shortcut reuse.
//! 6. Static `< 15px` UI font floor audit & zero duplicate `Ctrl+K`/`Esc` binding guard.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_core::element::{Runtime, create_root};
use workbench_core::command::{CoreEvent, SendDisposition, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    DiscoveredLocalSession, HarnessKind, LocalSessionImportOutcome, LocalSessionScanSummary,
    ThreadRunState, ThreadSearchPage, ThreadSearchResult, ThreadSummary, TranscriptItem,
    TurnMetrics, WorkbenchStore, WorkspaceProject,
};
use workbench_core::theme::ThemeMode;

use crate::bridge::{apply_ui_effect_immediate, handle_intent, reduce};
use crate::contracts::{
    FeatureCtx, OverlayDismissTarget, PaletteCommandSpec, SearchConsumer, UiIntent, WindowScope,
};
use crate::features;
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{DirtyFlags, UiStore};
use crate::theme::UiPreferences;
use crate::window::SettingsSection;

use super::import_modal::{
    ImportSessionsModalState, handle_import_modal_escape, open_imported_thread_from_modal,
    rescan_local_sessions, submit_import_selected_sessions, workspace_paths_match_with_platform,
};
use super::palette::{
    CommandPaletteState, PALETTE_COMMANDS, PALETTE_SEARCH_PAGE_SIZE, PaletteCommandKind,
    PaletteKeyAction, PaletteQueryDispatchPlan, PaletteRow, Scope, accept_palette_row,
    compute_palette_scroll_target, decide_palette_key_action, dispatch_palette_search,
    execute_builtin_command, filter_palette_commands, fuzzy_score_candidate,
    handle_palette_key_input, is_palette_command_mode, on_palette_query_changed,
    plan_palette_query_change, request_next_palette_page, search_store_threads_in_memory,
};
use super::{install, mount, state_for_store, sync_overlay_transitions};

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

struct TestHarness {
    ui: Rc<UiStore>,
    cx: FeatureCtx,
    sent_commands: Rc<RefCell<Vec<UiCommand>>>,
    emitted_intents: Rc<RefCell<Vec<UiIntent>>>,
}

fn with_test_harness<F>(model: WorkbenchStore, f: F)
where
    F: FnOnce(&TestHarness),
{
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let (owner, ()) = create_root(|| {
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
        let sent_commands = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let sent_c = Rc::clone(&sent_commands);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            sent_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));

        let emitted_intents = Rc::new(RefCell::new(Vec::<UiIntent>::new()));
        let emitted_c = Rc::clone(&emitted_intents);
        let ui_emit = Rc::clone(&ui);
        let emit: Rc<dyn Fn(UiIntent)> = Rc::new(move |intent: UiIntent| {
            emitted_c.borrow_mut().push(intent.clone());
            handle_intent(&ui_emit, intent);
        });

        let ports = Rc::new(features::build_feature_ports(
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
        install(&cx);

        let harness = TestHarness {
            ui,
            cx,
            sent_commands,
            emitted_intents,
        };
        f(&harness);
    });
    owner.dispose();
}

fn deliver_core_event(ui: &UiStore, event: CoreEvent) {
    let mut dirty = DirtyFlags::default();
    let mut effects = Vec::new();
    reduce(ui, event, &mut dirty, &mut effects);
    ui.commit_dirty(&dirty);
    for effect in effects {
        apply_ui_effect_immediate(ui, effect);
    }
}

fn sample_thread(id: &str, ws_id: &str, title: &str, harness: HarnessKind) -> ThreadSummary {
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: ws_id.to_owned(),
        title: title.to_owned(),
        harness,
        native_session_id: Some(format!("native-{id}")),
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_790_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        transcript: vec![TranscriptItem::user(
            format!("u-{id}"),
            format!("请检查 {title} 的上下文逻辑"),
            "10:00",
        )],
        archived_history_pages: Vec::new(),
        total_transcript_items: 1,
        earliest_loaded_seq: Some(1),
        latest_loaded_seq: Some(1),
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

fn sample_discovered(
    harness: HarnessKind,
    id: &str,
    title: &str,
    ws: &str,
    already_imported: bool,
    unimportable_reason: Option<&str>,
) -> DiscoveredLocalSession {
    DiscoveredLocalSession {
        harness,
        external_session_id: id.to_owned(),
        title: title.to_owned(),
        workspace_path: ws.to_owned(),
        updated_at_ms: 1_790_000_000_000,
        updated_label: "5 分钟前".to_owned(),
        message_count: if unimportable_reason.is_some() { 0 } else { 6 },
        source_path: Some(format!("/tmp/{id}.jsonl")),
        model_id: None,
        thinking_level: None,
        already_imported,
        existing_thread_id: already_imported.then(|| format!("thr-{id}")),
        existing_thread_archived: false,
        unimportable_reason: unimportable_reason.map(str::to_owned),
    }
}

#[test]
fn five_domain_aggregation_and_palette_command_registry_consumption() {
    with_test_harness(WorkbenchStore::with_demo_data(), |h| {
        // Register external domain commands into `PaletteCommandRegistry` (including duplicate ID).
        h.cx.ports.palette_commands.register(PaletteCommandSpec {
            id: "aux.open_btw_sidebar",
            title: "打开旁白解释面板",
            subtitle: "在右栏开启 /btw 独立旁白对话",
            category: "辅助",
            shortcut_hint: Some("Ctrl+Shift+B"),
            keywords: &["btw", "aside", "旁白"],
        });
        h.cx.ports.palette_commands.register(PaletteCommandSpec {
            id: "settings.export_diagnostics",
            title: "导出运行诊断包",
            subtitle: "打包最近遥测与日志",
            category: "设置",
            shortcut_hint: None,
            keywords: &["diagnostics", "export", "诊断"],
        });
        // Duplicate ID must be ignored by `PaletteCommandRegistry`.
        h.cx.ports.palette_commands.register(PaletteCommandSpec {
            id: "aux.open_btw_sidebar",
            title: "重复条目",
            subtitle: "不应覆盖",
            category: "辅助",
            shortcut_hint: None,
            keywords: &[],
        });

        let rev_before = h.ui.signals.overlay_rev.get_untracked();
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        let state = state_for_store(&h.ui);
        sync_overlay_transitions(&h.cx, &state);
        assert!(h.ui.signals.overlay_rev.get_untracked() > rev_before);
        assert!(h.ui.overlays.borrow().palette_open);

        // Mount renders the five-domain command palette overlay without panicking.
        let _ = mount(h.cx.clone());

        // Domain 1 (Threads), Domain 2 (Commands), Domain 3 (Workspaces), Domain 5 (Registered).
        let rows_all = state.palette.borrow().rows();
        assert!(rows_all.iter().any(|r| matches!(r, PaletteRow::Thread(_))));
        assert!(
            rows_all
                .iter()
                .any(|r| matches!(r, PaletteRow::Workspace(_)))
        );
        assert!(
            rows_all
                .iter()
                .any(|r| matches!(r, PaletteRow::Command(PaletteCommandKind::NewThreadDefault)))
        );
        assert!(
            rows_all
                .iter()
                .any(|r| matches!(r, PaletteRow::RegisteredCommand(_)))
        );

        // Domain 4 (All 8 SettingsSection direct jumps in Settings scope + settings registry cmd).
        state.palette.borrow_mut().set_scope(Scope::Settings);
        let rows_settings = state.palette.borrow().rows();
        for section in SettingsSection::ALL {
            assert!(
                rows_settings.contains(&PaletteRow::SettingsSection(section)),
                "missing SettingsSection direct jump for {section:?}"
            );
        }
        assert!(
            rows_settings
                .iter()
                .any(|r| matches!(r, PaletteRow::RegisteredCommand(_)))
        );

        // Command mode `>` surfaces all 23 built-ins + both external registry commands.
        on_palette_query_changed(&h.cx, &state, ">".to_owned());
        let rows_cmd = state.palette.borrow().rows();
        assert_eq!(rows_cmd.len(), PALETTE_COMMANDS.len() + 2);
        assert!(
            h.sent_commands.borrow().is_empty(),
            "`>` command mode must never dispatch SQLite search"
        );

        // Filter & accept registered domain command -> dispatches UiIntent::Custom("palette", id).
        on_palette_query_changed(&h.cx, &state, "> 旁白".to_owned());
        let filtered_rows = state.palette.borrow().rows();
        assert_eq!(filtered_rows.len(), 1);
        assert!(matches!(filtered_rows[0], PaletteRow::RegisteredCommand(_)));

        accept_palette_row(&h.cx, &state, Some(0));
        assert!(!h.ui.overlays.borrow().palette_open);
        assert!(h.emitted_intents.borrow().iter().any(|intent| {
            matches!(
                intent,
                UiIntent::Custom {
                    domain: "palette",
                    action,
                    ..
                } if action == "aux.open_btw_sidebar"
            )
        }));
    });
}

#[test]
fn palette_search_consumer_isolation_stale_generation_invalidation_and_pagination() {
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/demo"));
    store.active_workspace_id = "ws-1".to_owned();
    let sidebar_thread = sample_thread("thr-sidebar", "ws-1", "侧栏原有会话", HarnessKind::Codex);
    store.threads.push(sidebar_thread);

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);

        // Open palette and dispatch query "旧" under SearchConsumer::Palette.
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);

        let gen_old = state.palette.borrow_mut().mark_awaiting("旧".to_owned(), 0);
        state.palette.borrow_mut().query = "旧".to_owned();
        dispatch_palette_search(&h.cx, &state, "旧".to_owned(), 0);
        let palette_gen_after_old = h.ui.search_coordinator.borrow().palette_generation;
        let sidebar_gen_before = h.ui.search_coordinator.borrow().sidebar_generation;
        assert!(palette_gen_after_old >= 1);
        assert_eq!(sidebar_gen_before, 0);

        // Change query to "新" before "旧" reply arrives -> old generation becomes stale!
        let gen_new = state.palette.borrow_mut().mark_awaiting("新".to_owned(), 0);
        state.palette.borrow_mut().query = "新".to_owned();
        assert!(gen_new > gen_old);
        dispatch_palette_search(&h.cx, &state, "新".to_owned(), 0);
        assert!(h.ui.search_coordinator.borrow().palette_generation > palette_gen_after_old);

        // Deliver late reply for "旧" -> MUST be ignored by reducer & palette state!
        let stale_page = ThreadSearchPage {
            query: "旧".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: PALETTE_SEARCH_PAGE_SIZE,
            total_matches: 1,
            has_more: false,
            threads: vec![sample_thread(
                "thr-stale",
                "ws-1",
                "过期结果",
                HarnessKind::Pi,
            )],
            results: vec![ThreadSearchResult {
                thread_id: "thr-stale".to_owned(),
                title_matched: true,
                title_highlights: Vec::new(),
                body_hit: None,
                body_match_count: 0,
            }],
        };
        deliver_core_event(&h.ui, CoreEvent::SearchResults(stale_page));
        assert!(
            state.palette.borrow().awaiting_request.is_some(),
            "stale query reply must not satisfy new query"
        );
        assert!(
            !state
                .palette
                .borrow()
                .threads
                .iter()
                .any(|t| t.id == "thr-stale")
        );

        // Deliver fresh page-0 reply for "新" with has_more = true.
        let fresh_page0 = ThreadSearchPage {
            query: "新".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: PALETTE_SEARCH_PAGE_SIZE,
            total_matches: 2,
            has_more: true,
            threads: vec![sample_thread(
                "thr-fresh-0",
                "ws-1",
                "新结果第一页",
                HarnessKind::Codex,
            )],
            results: vec![ThreadSearchResult {
                thread_id: "thr-fresh-0".to_owned(),
                title_matched: true,
                title_highlights: Vec::new(),
                body_hit: None,
                body_match_count: 0,
            }],
        };
        deliver_core_event(&h.ui, CoreEvent::SearchResults(fresh_page0));
        sync_overlay_transitions(&h.cx, &state);
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(state.palette.borrow().threads.len(), 1);
        assert_eq!(state.palette.borrow().threads[0].id, "thr-fresh-0");
        assert!(
            state
                .palette
                .borrow()
                .rows()
                .contains(&PaletteRow::LoadMoreThreads)
        );
        // Sidebar store must remain 100% untouched by Palette search!
        assert_eq!(h.ui.model.borrow().threads.len(), 1);
        assert_eq!(h.ui.model.borrow().threads[0].id, "thr-sidebar");
        assert_eq!(h.ui.search_coordinator.borrow().sidebar_generation, 0);

        // Request page 1 via pagination helper and verify append + deduplication.
        request_next_palette_page(&h.cx, &state);
        let fresh_page1 = ThreadSearchPage {
            query: "新".to_owned(),
            inbox_only: false,
            page: 1,
            page_size: PALETTE_SEARCH_PAGE_SIZE,
            total_matches: 2,
            has_more: false,
            threads: vec![
                sample_thread("thr-fresh-0", "ws-1", "新结果第一页", HarnessKind::Codex),
                sample_thread("thr-fresh-1", "ws-1", "新结果第二页", HarnessKind::Agy),
            ],
            results: vec![ThreadSearchResult {
                thread_id: "thr-fresh-1".to_owned(),
                title_matched: true,
                title_highlights: Vec::new(),
                body_hit: None,
                body_match_count: 0,
            }],
        };
        deliver_core_event(&h.ui, CoreEvent::SearchResults(fresh_page1));
        sync_overlay_transitions(&h.cx, &state);
        assert_eq!(state.palette.borrow().threads.len(), 2);
        assert_eq!(state.palette.borrow().threads[1].id, "thr-fresh-1");
        assert!(!state.palette.borrow().has_more);

        // Close palette & reopen -> pending/late results from prior open MUST be dropped.
        let gen_before_close = h.ui.search_coordinator.borrow().palette_generation;
        h.cx.dispatch(UiIntent::ClosePalette);
        sync_overlay_transitions(&h.cx, &state);
        assert!(h.ui.search_coordinator.borrow().palette_generation > gen_before_close);
        assert!(h.ui.transient.borrow().palette_search_results.is_none());

        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        assert!(state.palette.borrow().open);
        assert!(state.palette.borrow().query.is_empty());
        assert_eq!(state.palette.borrow().threads[0].id, "thr-sidebar");
    });
}

#[test]
fn fuzzy_ranking_highlights_keyboard_navigation_and_ime_guards() {
    // Exact / prefix > substring > subsequence ranking.
    let (exact_score, exact_spans) =
        fuzzy_score_candidate("设置", "设置", &[]).expect("exact should match");
    let (prefix_score, _) =
        fuzzy_score_candidate("设置", "设置窗口", &[]).expect("prefix should match");
    let (sub_score, sub_spans) =
        fuzzy_score_candidate("设置", "打开独立设置窗口", &[]).expect("substring should match");
    let (seq_score, seq_spans) =
        fuzzy_score_candidate("设窗", "打开独立设置窗口", &[]).expect("subsequence should match");
    assert!(exact_score > prefix_score);
    assert!(prefix_score > sub_score);
    assert!(sub_score > seq_score);
    assert!(!exact_spans.is_empty());
    assert!(!sub_spans.is_empty());
    assert!(!seq_spans.is_empty());

    // `>` command mode planning strictly intercepts without SQLite dispatch.
    assert!(is_palette_command_mode("> 主题"));
    assert!(matches!(
        plan_palette_query_change("> 主题"),
        PaletteQueryDispatchPlan::CommandMode { .. }
    ));
    assert_eq!(
        plan_palette_query_change("登录"),
        PaletteQueryDispatchPlan::LocalSearch {
            query: "登录".to_owned()
        }
    );
    assert!(
        filter_palette_commands("> 扫描 导入")
            .iter()
            .any(|c| c.kind == PaletteCommandKind::ImportLocalSessions)
    );

    // Keyboard Up/Down/Enter/Tab/Shift+Tab & IME composition pass-through.
    assert_eq!(
        decide_palette_key_action(true, true, 5, "ArrowDown", false, false),
        PaletteKeyAction::PassThrough
    );
    assert_eq!(
        decide_palette_key_action(true, true, 5, "Enter", false, false),
        PaletteKeyAction::PassThrough
    );
    assert_eq!(
        decide_palette_key_action(true, false, 5, "ArrowUp", false, false),
        PaletteKeyAction::MovePrev
    );
    assert_eq!(
        decide_palette_key_action(true, false, 5, "ArrowDown", false, false),
        PaletteKeyAction::MoveNext
    );
    assert_eq!(
        decide_palette_key_action(true, false, 5, "Enter", false, false),
        PaletteKeyAction::AcceptSelected
    );
    assert_eq!(
        decide_palette_key_action(true, false, 5, "Tab", false, false),
        PaletteKeyAction::CycleScopeNext
    );
    assert_eq!(
        decide_palette_key_action(true, false, 5, "Tab", false, true),
        PaletteKeyAction::CycleScopePrev
    );

    // Wrapping keyboard navigation & hiding pending page-0 rows during debounce.
    let store = WorkbenchStore::with_demo_data();
    let registry = crate::contracts::PaletteCommandRegistry::new();
    let mut state = CommandPaletteState::default();
    state.on_opened(&store, &registry, String::new(), Scope::Threads);
    assert!(state.active_item_count() > 0);
    state.step_selection(-1);
    assert_eq!(state.selected_index + 1, state.active_item_count());
    state.step_selection(1);
    assert_eq!(state.selected_index, 0);

    state.mark_awaiting("pending".to_owned(), 0);
    assert_eq!(
        state.active_item_count(),
        0,
        "page-0 awaiting search must hide stale rows"
    );

    // In-memory search matches title & transcript body with UTF-8 highlight spans.
    let mut mem_store = WorkbenchStore::empty_state();
    mem_store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-m", "/repo/mem"));
    mem_store.threads.push(sample_thread(
        "thr-title",
        "ws-m",
        "修复认证超时",
        HarnessKind::Codex,
    ));
    let mut body_thread = sample_thread("thr-body", "ws-m", "常规排查", HarnessKind::Pi);
    body_thread.transcript = vec![TranscriptItem::assistant(
        "a-1",
        "排查 SQLite 索引锁竞争问题已完成",
        "10:01",
        false,
    )];
    mem_store.threads.push(body_thread);
    let (matched_threads, matched_results) = search_store_threads_in_memory(&mem_store, "索引", 20);
    assert_eq!(matched_threads.len(), 1);
    assert_eq!(matched_threads[0].id, "thr-body");
    let body_hit = matched_results
        .get("thr-body")
        .and_then(|r| r.body_hit.as_ref())
        .expect("body hit should be populated");
    assert_eq!(body_hit.item_seq, 1);
    assert!(!body_hit.snippet_highlights.is_empty());
}

#[test]
fn import_modal_filters_multiselect_deduplication_and_state_transitions() {
    // Platform-aware workspace path matching (Windows case-insensitive + `/` vs `\`, Unix strict).
    assert!(workspace_paths_match_with_platform(
        "C:/Users/me/repo",
        r"c:\Users\me\repo\",
        true
    ));
    assert!(workspace_paths_match_with_platform("C:/", r"c:\", true));
    assert!(!workspace_paths_match_with_platform(
        "/workspace/Alpha",
        "/workspace/alpha",
        false
    ));
    assert!(workspace_paths_match_with_platform(
        "/workspace/alpha/",
        "/workspace/alpha",
        false
    ));

    let mut state = ImportSessionsModalState::default();
    state.on_opened(Some("/workspace/alpha".to_owned()), false, true);
    assert!(state.scanning);

    state.apply_scan_summary(LocalSessionScanSummary {
        sessions: vec![
            sample_discovered(
                HarnessKind::Codex,
                "codex-1",
                "修复登录鉴权",
                "/workspace/alpha",
                false,
                None,
            ),
            // Duplicate external session ID of codex-1 to verify deduplication guard.
            sample_discovered(
                HarnessKind::Codex,
                "codex-1",
                "修复登录鉴权（重复条目）",
                "/workspace/alpha",
                false,
                None,
            ),
            sample_discovered(
                HarnessKind::Agy,
                "agy-1",
                "排查渲染卡顿",
                "/workspace/alpha",
                true,
                None,
            ),
            sample_discovered(
                HarnessKind::Pi,
                "pi-1",
                "重构 SQLite 索引",
                "/workspace/beta",
                false,
                None,
            ),
            sample_discovered(
                HarnessKind::Agy,
                "agy-empty",
                "无正文占位",
                "/workspace/alpha",
                false,
                Some("无有效对话正文，暂不可导入"),
            ),
        ],
        skipped_count: 2,
        skipped_samples: vec!["corrupt.jsonl".to_owned()],
    });
    assert!(!state.scanning);
    assert_eq!(state.filtered_indices().len(), 5);
    assert_eq!(state.count_for_engine(Some(HarnessKind::Codex)), 2);
    assert_eq!(state.count_for_engine(Some(HarnessKind::Agy)), 2);
    assert_eq!(state.count_for_engine(Some(HarnessKind::Pi)), 1);

    // Already-imported & unimportable rows cannot be selected.
    state.toggle_selection(HarnessKind::Agy, "agy-1");
    state.toggle_selection(HarnessKind::Agy, "agy-empty");
    assert!(state.selected_keys.is_empty());

    // Select-all selects only importable unimported items and deduplicates submitted payload!
    state.toggle_select_all_unimported();
    assert_eq!(state.selected_keys.len(), 2);
    assert!(state.all_filtered_unimported_selected());
    let deduped_items = state.selected_import_items();
    assert_eq!(
        deduped_items.len(),
        2,
        "duplicate (harness, external_session_id) entries must be deduplicated"
    );

    // Second toggle clears selection.
    state.toggle_select_all_unimported();
    assert!(state.selected_keys.is_empty());

    // Engine + current workspace + keyword filtering.
    state.only_current_workspace = true;
    state.engine_filter = Some(HarnessKind::Codex);
    state.query = "登录".to_owned();
    assert_eq!(state.filtered_indices(), vec![0, 1]);
    state.toggle_selection(HarnessKind::Codex, "codex-1");
    assert_eq!(state.selected_import_items().len(), 1);

    // Applying import outcome transitions status -> already_imported and clears selection.
    let imported = sample_thread("thr-imported-1", "ws-1", "修复登录鉴权", HarnessKind::Codex);
    let mut imported = imported;
    imported.native_session_id = Some("codex-1".to_owned());
    state.importing = true;
    state.apply_import_outcome(&LocalSessionImportOutcome {
        imported_count: 1,
        skipped_duplicate_count: 1,
        failed_count: 0,
        created_workspaces: Vec::new(),
        workspaces: vec![WorkspaceProject::from_local_path(
            "ws-1",
            "/workspace/alpha",
        )],
        imported_threads: vec![imported],
        errors: Vec::new(),
    });
    assert!(!state.importing);
    assert!(state.sessions[0].already_imported);
    assert_eq!(
        state.sessions[0].existing_thread_id.as_deref(),
        Some("thr-imported-1")
    );
    assert!(state.selected_keys.is_empty());
    assert!(state.error_message.is_none());
    assert!(
        state
            .last_import_summary
            .as_deref()
            .is_some_and(|s| s.contains("已导入 1") && s.contains("跳过 1"))
    );
}

#[test]
fn import_modal_overlay_rev_observer_and_archived_guard_integration() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/main"));
    store.active_workspace_id = "ws-1".to_owned();
    store.threads.push(sample_thread(
        "thr-existing",
        "ws-1",
        "已有会话",
        HarnessKind::Agy,
    ));

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let rev0 = h.ui.signals.overlay_rev.get_untracked();

        // Open import modal -> bumps overlay_rev and sets overlays.import_sessions_open.
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        assert!(h.ui.signals.overlay_rev.get_untracked() > rev0);
        assert!(h.ui.overlays.borrow().import_sessions_open);
        assert!(state.import_sessions.borrow().open);

        // Mount renders cleanly without panicking.
        let _ = mount(h.cx.clone());

        // Deliver CoreEvent::LocalSessionsScanned -> observer hydrates sessions.
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(
                        HarnessKind::Codex,
                        "codex-99",
                        "修复缓存失效",
                        "/repo/main",
                        false,
                        None,
                    ),
                    sample_discovered(
                        HarnessKind::Agy,
                        "agy-arch",
                        "旧归档会话",
                        "/repo/main",
                        true,
                        None,
                    ),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        assert_eq!(state.import_sessions.borrow().sessions.len(), 2);

        // Rescan dispatches ScanLocalSessions when idle.
        rescan_local_sessions(&h.cx, &state);
        assert!(
            h.sent_commands
                .borrow()
                .iter()
                .any(|c| matches!(c, UiCommand::ScanLocalSessions { .. }))
        );

        // Select and submit -> dispatches UiCommand::ImportLocalSessions and enters `importing = true`
        // upon authoritative `ImportDispatchOutcome::Accepted` (`P1-13`).
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "codex-99");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(h.sent_commands.borrow().iter().any(
            |c| matches!(c, UiCommand::ImportLocalSessions { items, .. } if items.len() == 1)
        ));
        assert!(
            state.import_sessions.borrow().importing,
            "Accepted import dispatch must enter importing = true"
        );

        // While importing == true, duplicate submit / rescan / open_imported must all be blocked.
        let cmds_during_import = h.sent_commands.borrow().len();
        let intents_during_import = h.emitted_intents.borrow().len();
        rescan_local_sessions(&h.cx, &state);
        submit_import_selected_sessions(&h.cx, &state);
        open_imported_thread_from_modal(&h.cx, &state, "thr-existing".to_owned(), false);
        assert_eq!(h.sent_commands.borrow().len(), cmds_during_import);
        assert_eq!(h.emitted_intents.borrow().len(), intents_during_import);
        state.import_sessions.borrow_mut().importing = false;

        // Archived imported thread shows Info toast and does NOT close modal or select thread.
        let intents_before = h.emitted_intents.borrow().len();
        open_imported_thread_from_modal(&h.cx, &state, "thr-agy-arch".to_owned(), true);
        assert_eq!(h.emitted_intents.borrow().len(), intents_before);
        assert!(h.ui.overlays.borrow().import_sessions_open);
        assert!(h.ui.toast.borrow().is_visible());

        // Non-archived imported thread closes modal and dispatches SelectThread.
        open_imported_thread_from_modal(&h.cx, &state, "thr-existing".to_owned(), false);
        assert!(!h.ui.overlays.borrow().import_sessions_open);
        assert!(h.emitted_intents.borrow().iter().any(|i| {
            matches!(
                i,
                UiIntent::SelectThread { thread_id, .. } if thread_id == "thr-existing"
            )
        }));

        // Esc dismissal via parent DismissOverlay cleans up palette state cleanly.
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: Some("hello".to_owned()),
        });
        sync_overlay_transitions(&h.cx, &state);
        assert!(state.palette.borrow().open);
        h.cx.dispatch(UiIntent::DismissOverlay(
            OverlayDismissTarget::CommandPalette,
        ));
        assert!(!h.ui.overlays.borrow().palette_open);
        assert!(!state.palette.borrow().open);
    });
}

#[test]
fn static_guard_zero_sub_15px_ui_fonts_and_no_duplicate_root_shortcuts() {
    let sources = [
        ("mod.rs", include_str!("mod.rs")),
        ("palette.rs", include_str!("palette.rs")),
        ("import_modal.rs", include_str!("import_modal.rs")),
    ];

    let forbidden_font_calls = [
        "theme.fonts.meta(",
        "theme.fonts.caption(",
        "theme.fonts.engine_badge(",
        "theme.fonts.micro_label(",
        "theme.typo.caption_size",
    ];
    let forbidden_global_shortcut_regs = [
        "on_key(\"mod+k\"",
        "on_key_with(\"mod+k\"",
        "on_key(\"escape\"",
        "KeyScope::App",
    ];

    // `mod.rs` (root `install`) must NEVER register any root/app-lifetime key bindings.
    let mod_src = sources[0].1;
    assert!(
        !mod_src.contains("on_key(") && !mod_src.contains("on_key_with("),
        "mod.rs must not register any root/app-lifetime key bindings"
    );

    for (name, src) in sources {
        for forbidden in forbidden_font_calls {
            assert!(
                !src.contains(forbidden),
                "{name} must not call sub-15px font helper `{forbidden}`"
            );
        }
        for forbidden in forbidden_global_shortcut_regs {
            assert!(
                !src.contains(forbidden),
                "{name} must not register duplicate global/root shortcut `{forbidden}`"
            );
        }

        // Any modal-scoped `on_key_with("escape"` in palette/import must use `When::Always`
        // (and never `mod+k`).
        let mut key_cursor = src;
        while let Some(pos) = key_cursor.find("on_key_with(") {
            let after = &key_cursor[pos + "on_key_with(".len()..];
            let window: String = after.chars().take(240).collect();
            assert!(
                !window.contains("\"mod+k\""),
                "{name} must not register duplicate `mod+k` shortcut"
            );
            if window.trim_start().starts_with("\"escape\"") {
                assert!(
                    window.contains("When::Always"),
                    "{name} modal-scoped escape binding must use `When::Always`"
                );
            }
            key_cursor = after;
        }

        // Check every literal `.text_size(px(N))` call is >= 15.0 px.
        let mut cursor = src;
        while let Some(pos) = cursor.find(".text_size(px(") {
            let after = &cursor[pos + ".text_size(px(".len()..];
            if let Some(end) = after.find(')') {
                let num_str = after[..end].trim();
                if let Ok(val) = num_str.parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{name} contains forbidden UI font size `.text_size(px({val}))` < 15.0px"
                    );
                }
            }
            cursor = after;
        }
    }
}

#[test]
fn p1_1_focused_input_up_down_enter_first_escape_and_load_more_routing() {
    with_test_harness(WorkbenchStore::with_demo_data(), |h| {
        let state = state_for_store(&h.ui);
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        assert!(state.palette.borrow().open);
        assert_eq!(state.palette.borrow().selected_index, 0);

        // Simulated focused-input ArrowDown / ArrowUp (Windows/Linux via modal `When::Always`
        // + `handle_palette_key_input`) advances and wraps selection immediately.
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "ArrowDown", false, false, false, None),
            PaletteKeyAction::MoveNext
        );
        assert_eq!(state.palette.borrow().selected_index, 1);
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "ArrowUp", false, false, false, None),
            PaletteKeyAction::MovePrev
        );
        assert_eq!(state.palette.borrow().selected_index, 0);

        // During Chinese IME composition, Up/Down/Enter/Escape must all pass through without
        // moving selection or closing the palette.
        state.palette.borrow_mut().is_composing = true;
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "ArrowDown", false, false, false, None),
            PaletteKeyAction::PassThrough
        );
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "Escape", false, false, false, None),
            PaletteKeyAction::PassThrough
        );
        assert!(h.ui.overlays.borrow().palette_open);
        assert_eq!(state.palette.borrow().selected_index, 0);
        state.palette.borrow_mut().is_composing = false;

        // First-press Escape while input is focused immediately dismisses the palette via
        // parent `DismissOverlay(CommandPalette)` (not merely blurring the text field).
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "Escape", false, false, false, None),
            PaletteKeyAction::Dismiss
        );
        assert!(!h.ui.overlays.borrow().palette_open);
        assert!(!state.palette.borrow().open);
        assert!(h.emitted_intents.borrow().iter().any(|i| matches!(
            i,
            UiIntent::DismissOverlay(OverlayDismissTarget::CommandPalette)
        )));

        // Non-closing row (`LoadMoreThreads`) triggered via Enter keeps palette open and
        // dispatches page 1.
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        {
            let mut pal = state.palette.borrow_mut();
            pal.scope = Scope::Threads;
            pal.has_more = true;
            pal.total_matches = 25;
            let load_more_idx = pal
                .rows()
                .iter()
                .position(|r| matches!(r, PaletteRow::LoadMoreThreads))
                .expect("LoadMoreThreads row must exist when has_more == true");
            pal.selected_index = load_more_idx;
        }
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "Enter", false, false, false, None),
            PaletteKeyAction::AcceptSelected
        );
        assert!(
            state.palette.borrow().open,
            "LoadMoreThreads must keep palette open"
        );
        assert!(state.palette.borrow().is_loading_more());

        // Import modal: first-press Escape closes cleanly when idle, blocked when composing.
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        assert!(state.import_sessions.borrow().open);
        state.import_sessions.borrow_mut().is_composing = true;
        assert!(!handle_import_modal_escape(&h.cx, &state));
        assert!(h.ui.overlays.borrow().import_sessions_open);
        state.import_sessions.borrow_mut().is_composing = false;
        assert!(handle_import_modal_escape(&h.cx, &state));
        assert!(!h.ui.overlays.borrow().import_sessions_open);
        assert!(!state.import_sessions.borrow().open);
    });
}

#[test]
fn p1_2_search_threads_error_isolation_across_sidebar_stale_and_palette_requests() {
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/iso"));
    store.active_workspace_id = "ws-1".to_owned();
    store.threads.push(sample_thread(
        "thr-base",
        "ws-1",
        "基础会话",
        HarnessKind::Codex,
    ));

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);

        // Case 1: Sidebar search is in-flight -> Palette search P queues behind it ->
        // Sidebar fails with `CoreEvent::Error("SearchThreads")` -> reducer promotes P ->
        // Palette MUST keep awaiting P, show NO Sidebar error, and apply P's `SearchResults`!
        h.cx.dispatch(UiIntent::SearchThreads {
            consumer: SearchConsumer::Sidebar,
            query: "sidebar-q".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
        });
        assert!(
            h.ui.search_coordinator
                .borrow()
                .in_flight
                .as_ref()
                .is_some_and(|r| r.consumer == SearchConsumer::Sidebar)
        );

        state.palette.borrow_mut().query = "palette-q".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting("palette-q".to_owned(), 0);
        dispatch_palette_search(&h.cx, &state, "palette-q".to_owned(), 0);
        assert!(h.ui.search_coordinator.borrow().queued_palette.is_some());

        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "SearchThreads".to_owned(),
                message: "sidebar syntax error".to_owned(),
            },
        );
        assert!(
            state.palette.borrow().awaiting_request.is_some(),
            "Sidebar SearchThreads error must NEVER clear queued/promoted Palette awaiting_request"
        );
        assert!(
            state.palette.borrow().search_error.is_none(),
            "Sidebar SearchThreads error must NEVER leak into Palette search_error"
        );

        // Now deliver Palette's valid SearchResults -> must land cleanly!
        deliver_core_event(
            &h.ui,
            CoreEvent::SearchResults(ThreadSearchPage {
                query: "palette-q".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: PALETTE_SEARCH_PAGE_SIZE,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-palette-ok",
                    "ws-1",
                    "Palette 合法结果",
                    HarnessKind::Agy,
                )],
                results: vec![ThreadSearchResult {
                    thread_id: "thr-palette-ok".to_owned(),
                    title_matched: true,
                    title_highlights: Vec::new(),
                    body_hit: None,
                    body_match_count: 0,
                }],
            }),
        );
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(state.palette.borrow().threads.len(), 1);
        assert_eq!(state.palette.borrow().threads[0].id, "thr-palette-ok");

        // Case 2: Old Palette query "a" is in-flight -> user edits to "ab" (awaiting in debounce,
        // `dispatched == false`) -> old "a" fails -> MUST NOT swallow "ab"'s awaiting_request!
        state.palette.borrow_mut().query = "a".to_owned();
        state.palette.borrow_mut().mark_awaiting("a".to_owned(), 0);
        dispatch_palette_search(&h.cx, &state, "a".to_owned(), 0);

        state.palette.borrow_mut().query = "ab".to_owned();
        state.palette.borrow_mut().mark_awaiting("ab".to_owned(), 0);
        // Note: "ab" is NOT dispatched yet (simulating the 90ms debounce window).
        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "SearchThreads".to_owned(),
                message: "stale query a failed".to_owned(),
            },
        );
        assert!(
            state
                .palette
                .borrow()
                .awaiting_request
                .as_ref()
                .is_some_and(|r| r.query == "ab" && !r.dispatched),
            "error from stale query `a` must not clear newer debounced query `ab`"
        );
        assert!(state.palette.borrow().search_error.is_none());

        // Now "ab" dispatches and succeeds -> lands cleanly!
        dispatch_palette_search(&h.cx, &state, "ab".to_owned(), 0);
        deliver_core_event(
            &h.ui,
            CoreEvent::SearchResults(ThreadSearchPage {
                query: "ab".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: PALETTE_SEARCH_PAGE_SIZE,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-ab-ok",
                    "ws-1",
                    "新查询 ab 结果",
                    HarnessKind::Pi,
                )],
                results: vec![ThreadSearchResult {
                    thread_id: "thr-ab-ok".to_owned(),
                    title_matched: true,
                    title_highlights: Vec::new(),
                    body_hit: None,
                    body_match_count: 0,
                }],
            }),
        );
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(state.palette.borrow().threads[0].id, "thr-ab-ok");

        // Case 3: Palette's own dispatched request fails (no remaining Palette work in coordinator)
        // -> awaiting_request unlocks and error message is surfaced.
        state.palette.borrow_mut().query = "broken".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting("broken".to_owned(), 0);
        dispatch_palette_search(&h.cx, &state, "broken".to_owned(), 0);
        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "SearchThreads".to_owned(),
                message: "fts5 malformed MATCH".to_owned(),
            },
        );
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(
            state.palette.borrow().search_error.as_deref(),
            Some("fts5 malformed MATCH")
        );
    });
}

#[test]
fn p1_3_import_outcome_auto_closes_and_selects_first_thread_only_when_user_stayed() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/imp"));
    store.active_workspace_id = "ws-1".to_owned();
    store.threads.push(sample_thread(
        "thr-origin",
        "ws-1",
        "原会话",
        HarnessKind::Codex,
    ));
    store.threads.push(sample_thread(
        "thr-other",
        "ws-1",
        "用户切换去的新会话",
        HarnessKind::Pi,
    ));
    store.active_thread_id = Some("thr-origin".to_owned());

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);

        // Direction A: User stays on `thr-origin` -> auto-closes modal & opens first imported thread.
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-auto-1",
                    "首个导入会话",
                    "/repo/imp",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-auto-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert_eq!(
            state
                .import_sessions
                .borrow()
                .import_origin_thread_id
                .as_deref(),
            Some("thr-origin")
        );

        let mut imported1 = sample_thread(
            "thr-imported-first",
            "ws-1",
            "首个导入会话",
            HarnessKind::Codex,
        );
        imported1.native_session_id = Some("ext-auto-1".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/imp")],
                imported_threads: vec![imported1],
                errors: Vec::new(),
            }),
        );
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_thread_id
                .is_none(),
            "import_origin_thread_id must be consumed via take()"
        );
        assert!(
            !h.ui.overlays.borrow().import_sessions_open,
            "import modal must auto-close when user stayed on origin thread"
        );
        assert!(h.emitted_intents.borrow().iter().any(|i| matches!(
            i,
            UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id,
                target_seq: None,
            } if thread_id == "thr-imported-first"
        )));

        // Direction B: User switches away to `thr-other` before import finishes -> MUST NOT hijack!
        h.ui.model.borrow_mut().active_thread_id = Some("thr-origin".to_owned());
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Pi,
                    "ext-auto-2",
                    "迟到导入会话",
                    "/repo/imp",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Pi, "ext-auto-2");
        submit_import_selected_sessions(&h.cx, &state);

        // User manually switches to `thr-other` while import is running.
        h.ui.model.borrow_mut().active_thread_id = Some("thr-other".to_owned());
        let intents_before = h.emitted_intents.borrow().len();

        let mut imported2 =
            sample_thread("thr-imported-late", "ws-1", "迟到导入会话", HarnessKind::Pi);
        imported2.native_session_id = Some("ext-auto-2".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/imp")],
                imported_threads: vec![imported2],
                errors: Vec::new(),
            }),
        );
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_thread_id
                .is_none()
        );
        assert!(
            h.ui.overlays.borrow().import_sessions_open,
            "modal must NOT auto-close when user switched away"
        );
        assert!(
            !h.emitted_intents.borrow()[intents_before..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::SelectThread { thread_id, .. } if thread_id == "thr-imported-late"
                )),
            "late import outcome must NEVER hijack active thread after user switched away"
        );
    });
}

#[test]
fn p2_scroll_follow_active_import_esc_lock_focus_ports_and_standard_custom_entry() {
    // P2-1: pure scroll visibility computation keeps selected row visible.
    assert_eq!(compute_palette_scroll_target(0, 0.0, 220.0, false), None);
    assert_eq!(compute_palette_scroll_target(3, 0.0, 220.0, false), None);
    let scroll_down = compute_palette_scroll_target(8, 0.0, 220.0, false)
        .expect("row 8 below 220px viewport must scroll down");
    assert!(scroll_down > 150.0);
    // Once scrolled down, row 8 is visible (no redundant scroll).
    assert_eq!(
        compute_palette_scroll_target(8, scroll_down, 220.0, false),
        None
    );
    // Wrapping back to row 0 scrolls back to top.
    assert_eq!(
        compute_palette_scroll_target(0, scroll_down, 220.0, false),
        Some(0.0)
    );

    with_test_harness(WorkbenchStore::with_demo_data(), |h| {
        let state = state_for_store(&h.ui);

        // P2-2: Active-import lock blocks Esc dismissal (`handle_import_modal_escape` AND
        // `DismissOverlay(ImportSessionsModal)`) and preserves `importing == true`.
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        state.import_sessions.borrow_mut().importing = true;
        assert!(!handle_import_modal_escape(&h.cx, &state));
        h.cx.dispatch(UiIntent::DismissOverlay(
            OverlayDismissTarget::ImportSessionsModal,
        ));
        assert!(h.ui.overlays.borrow().import_sessions_open);
        assert!(state.import_sessions.borrow().open);
        assert!(state.import_sessions.borrow().importing);
        // `open_palette_scope` must also refuse to interrupt active import.
        h.cx.dispatch(UiIntent::Custom {
            domain: "commands",
            action: "open_palette_scope".to_owned(),
            payload: Some("commands".to_owned()),
        });
        assert!(h.ui.overlays.borrow().import_sessions_open);
        assert!(!h.ui.overlays.borrow().palette_open);
        state.import_sessions.borrow_mut().importing = false;
        h.cx.dispatch(UiIntent::CloseImportModal);
        sync_overlay_transitions(&h.cx, &state);

        // P2-4: `FilterSidebar` and `FocusComposer` prefer frozen `focus_consumers` port with
        // ZERO redundant `Custom` intent when a consumer is registered.
        let sidebar_focused = Rc::new(Cell::new(false));
        let composer_focused = Rc::new(Cell::new(false));
        {
            let sb = Rc::clone(&sidebar_focused);
            h.cx.register_focus_region_consumer(ShellFocusRegion::Sidebar, move || {
                sb.set(true);
                true
            });
            let comp = Rc::clone(&composer_focused);
            h.cx.register_focus_region_consumer(ShellFocusRegion::Composer, move || {
                comp.set(true);
                true
            });
        }
        let intents_before = h.emitted_intents.borrow().len();
        execute_builtin_command(&h.cx, &state, PaletteCommandKind::FilterSidebar);
        execute_builtin_command(&h.cx, &state, PaletteCommandKind::FocusComposer);
        assert!(sidebar_focused.get());
        assert!(composer_focused.get());
        assert!(
            !h.emitted_intents.borrow()[intents_before..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::Custom {
                        domain: "sidebar" | "composer",
                        ..
                    }
                )),
            "registered focus_consumers must avoid redundant Custom intents"
        );

        // P2-5: `open_palette_scope` switches scope immediately when palette is already open;
        // `open_import_modal` routes through `ClosePalette` to invalidate Palette search generation.
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        assert_eq!(state.palette.borrow().scope, Scope::All);

        h.cx.dispatch(UiIntent::Custom {
            domain: "commands",
            action: "open_palette_scope".to_owned(),
            payload: Some("settings".to_owned()),
        });
        assert_eq!(state.palette.borrow().scope, Scope::Settings);
        assert!(state.pending_palette_scope.borrow().is_none());

        let gen_before = h.ui.search_coordinator.borrow().palette_generation;
        h.ui.transient.borrow_mut().palette_search_results = Some(ThreadSearchPage {
            query: "old".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 20,
            total_matches: 0,
            has_more: false,
            threads: Vec::new(),
            results: Vec::new(),
        });
        h.cx.dispatch(UiIntent::Custom {
            domain: "commands",
            action: "open_import_modal".to_owned(),
            payload: None,
        });
        assert!(!h.ui.overlays.borrow().palette_open);
        assert!(h.ui.overlays.borrow().import_sessions_open);
        assert!(
            h.ui.search_coordinator.borrow().palette_generation > gen_before,
            "open_import_modal must route through ClosePalette to invalidate Palette search"
        );
        assert!(h.ui.transient.borrow().palette_search_results.is_none());
    });
}

#[test]
fn p1_05_remote_open_resync_and_close_invalidate_prompt_rail_and_bump_active_target_rev() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::model::SequencedTranscriptItem;
    use workbench_core::peer::{RemoteResyncReason, RemoteThreadSummary};

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/p105"));
    store.active_workspace_id = "ws-1".to_owned();
    store.threads.push(sample_thread(
        "thr-shared-id",
        "ws-1",
        "本地会话 A",
        HarnessKind::Codex,
    ));
    store.active_thread_id = Some("thr-shared-id".to_owned());

    with_test_harness(store, |h| {
        let make_summary = |host: &str, tid: &str| RemoteThreadSummary {
            host_id: host.to_owned(),
            shared_workspace_id: "sw-1".to_owned(),
            thread_id: tid.to_owned(),
            title: format!("远端 {host}/{tid}"),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Idle,
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 1,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let make_page = |tid: &str, item_id: &str| workbench_core::model::TranscriptPage {
            thread_id: tid.to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 1,
                item: TranscriptItem::user(item_id, "远端提问", "10:00"),
            }],
            total_items: 1,
            earliest_seq: Some(1),
            latest_seq: Some(1),
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };

        // 1. Local A -> Remote B (same thread_id!) via SelectThread + RemoteThreadOpened
        h.cx.dispatch(UiIntent::SelectThread {
            host_id: Some("peer-b".to_owned()),
            shared_workspace_id: Some("sw-1".to_owned()),
            thread_id: "thr-shared-id".to_owned(),
            target_seq: None,
        });
        let target_rev_0 = h.ui.signals.active_target_rev.get_untracked();
        let rail_rev_0 = h.ui.signals.prompt_rail_rev.get_untracked();
        let mut dirty_open = DirtyFlags::default();
        let mut effects = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::RemoteThreadOpened {
                host_id: "peer-b".to_owned(),
                thread: make_summary("peer-b", "thr-shared-id"),
                snapshot: make_page("thr-shared-id", "u-rem-1"),
                pending_interactions: Vec::new(),
                subscription_id: 1,
            },
            &mut dirty_open,
            &mut effects,
        );
        assert!(
            dirty_open.prompt_rail,
            "RemoteThreadOpened must mark dirty.prompt_rail"
        );
        assert!(dirty_open.active_thread_changed);
        h.ui.commit_dirty(&dirty_open);
        assert!(h.ui.signals.active_target_rev.get_untracked() > target_rev_0);
        assert!(h.ui.signals.prompt_rail_rev.get_untracked() > rail_rev_0);
        assert!(
            h.ui.model
                .borrow()
                .active_remote_thread
                .as_ref()
                .is_some_and(|v| v.host_id == "peer-b" && v.summary.thread_id == "thr-shared-id")
        );

        // 1b. Remote B -> Remote C (two remote hosts sharing identical thread_id!)
        h.cx.dispatch(UiIntent::SelectThread {
            host_id: Some("peer-c".to_owned()),
            shared_workspace_id: Some("sw-1".to_owned()),
            thread_id: "thr-shared-id".to_owned(),
            target_seq: None,
        });
        let target_rev_0b = h.ui.signals.active_target_rev.get_untracked();
        let rail_rev_0b = h.ui.signals.prompt_rail_rev.get_untracked();
        let mut dirty_open_c = DirtyFlags::default();
        let mut effects_c = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::RemoteThreadOpened {
                host_id: "peer-c".to_owned(),
                thread: make_summary("peer-c", "thr-shared-id"),
                snapshot: make_page("thr-shared-id", "u-rem-c1"),
                pending_interactions: Vec::new(),
                subscription_id: 2,
            },
            &mut dirty_open_c,
            &mut effects_c,
        );
        assert!(
            dirty_open_c.prompt_rail,
            "switching between two remote hosts with identical thread_id must mark dirty.prompt_rail"
        );
        assert!(dirty_open_c.active_thread_changed);
        h.ui.commit_dirty(&dirty_open_c);
        assert!(h.ui.signals.active_target_rev.get_untracked() > target_rev_0b);
        assert!(h.ui.signals.prompt_rail_rev.get_untracked() > rail_rev_0b);

        // 2. Remote C resynced -> must ALSO mark dirty.prompt_rail & bump active_target_rev
        let target_rev_1 = h.ui.signals.active_target_rev.get_untracked();
        let rail_rev_1 = h.ui.signals.prompt_rail_rev.get_untracked();
        let mut dirty_resync = DirtyFlags::default();
        let mut effects2 = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::RemoteThreadResynced {
                host_id: "peer-c".to_owned(),
                thread_id: "thr-shared-id".to_owned(),
                items: vec![SequencedTranscriptItem {
                    item_seq: 2,
                    item: TranscriptItem::user("u-rem-2", "重同步提问", "10:01"),
                }],
                latest_seq: Some(2),
                thread: Some(make_summary("peer-c", "thr-shared-id")),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::Reconnected,
            },
            &mut dirty_resync,
            &mut effects2,
        );
        assert!(
            dirty_resync.prompt_rail,
            "RemoteThreadResynced must mark dirty.prompt_rail"
        );
        h.ui.commit_dirty(&dirty_resync);
        assert!(h.ui.signals.active_target_rev.get_untracked() > target_rev_1);
        assert!(h.ui.signals.prompt_rail_rev.get_untracked() > rail_rev_1);

        // 3. Remote C closed -> must mark dirty.prompt_rail & bump active_target_rev
        let target_rev_2 = h.ui.signals.active_target_rev.get_untracked();
        let rail_rev_2 = h.ui.signals.prompt_rail_rev.get_untracked();
        let mut dirty_close = DirtyFlags::default();
        let mut effects3 = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::RemoteThreadClosed {
                host_id: "peer-c".to_owned(),
                thread_id: "thr-shared-id".to_owned(),
            },
            &mut dirty_close,
            &mut effects3,
        );
        assert!(
            dirty_close.prompt_rail,
            "RemoteThreadClosed must mark dirty.prompt_rail"
        );
        h.ui.commit_dirty(&dirty_close);
        assert!(h.ui.signals.active_target_rev.get_untracked() > target_rev_2);
        assert!(h.ui.signals.prompt_rail_rev.get_untracked() > rail_rev_2);
    });
}

#[test]
fn p1_15_btw_explain_delta_bumps_only_btw_stream_rev_while_finished_bumps_aux_rev() {
    with_test_harness(WorkbenchStore::empty_state(), |h| {
        let aux0 = h.ui.signals.aux_rev.get_untracked();
        let stream0 = h.ui.signals.btw_stream_rev.get_untracked();

        let mut dirty_delta = DirtyFlags::default();
        let mut effects = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::BtwExplainDelta {
                request_id: "btw-req-1".to_owned(),
                thread_id: "thr-1".to_owned(),
                delta: "流式增量片段".to_owned(),
            },
            &mut dirty_delta,
            &mut effects,
        );
        assert!(dirty_delta.btw_stream);
        assert!(
            !dirty_delta.aux,
            "BtwExplainDelta MUST NOT set dirty.aux (prevents full auxiliary/scratchpad rebuild)"
        );
        h.ui.commit_dirty(&dirty_delta);
        assert_eq!(h.ui.signals.btw_stream_rev.get_untracked(), stream0 + 1);
        assert_eq!(h.ui.signals.aux_rev.get_untracked(), aux0);

        let mut dirty_fin = DirtyFlags::default();
        let mut effects2 = Vec::new();
        reduce(
            &h.ui,
            CoreEvent::BtwExplainFinished {
                request_id: "btw-req-1".to_owned(),
                thread_id: "thr-1".to_owned(),
                ok: true,
                error: None,
            },
            &mut dirty_fin,
            &mut effects2,
        );
        assert!(dirty_fin.btw_stream);
        assert!(dirty_fin.aux);
        h.ui.commit_dirty(&dirty_fin);
        assert_eq!(h.ui.signals.btw_stream_rev.get_untracked(), stream0 + 2);
        assert_eq!(h.ui.signals.aux_rev.get_untracked(), aux0 + 1);
    });
}

#[test]
fn p1_01_and_p2_05_preflight_context_registration_and_mark_changes_read_single_writer() {
    use workbench_core::command::CommandSendError;
    use workbench_core::model::DraftAnnotation;

    use crate::contracts::{
        DIFF_ANNOTATION_TARGET_PREFIX, DraftSubmitSource, PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
        PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest, SendDraftPayload,
    };
    use crate::store::diff_annotations_fingerprint;

    struct LoadingThenReadyReviewer {
        seen_context_fp: RefCell<Option<String>>,
        ready: Cell<bool>,
    }
    impl PreflightReviewPort for LoadingThenReadyReviewer {
        fn review_before_submit(
            &self,
            ui: &UiStore,
            request: &PreflightReviewRequest,
        ) -> PreflightReviewOutcome {
            if let Some(ctx) = ui.preflight_context(request.request_id) {
                *self.seen_context_fp.borrow_mut() = Some(ctx.annotations_fingerprint);
            }
            if self.ready.get() {
                PreflightReviewOutcome::Ready
            } else {
                PreflightReviewOutcome::Loading {
                    request_id: request.request_id,
                }
            }
        }
    }

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/p101"));
    store.active_workspace_id = "ws-1".to_owned();
    let mut t = sample_thread("thr-q", "ws-1", "队列会话", HarnessKind::Codex);
    t.has_unread_changes = true;
    store.threads.push(t);
    store.active_thread_id = Some("thr-q".to_owned());

    with_test_harness(store, |h| {
        // 1. P1-01: Queued Diff-annotated payload registers immutable PreflightRequestContext.
        let reviewer = Rc::new(LoadingThenReadyReviewer {
            seen_context_fp: RefCell::new(None),
            ready: Cell::new(false),
        });
        h.cx.register_preflight_reviewer(
            PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
            Rc::clone(&reviewer) as Rc<dyn PreflightReviewPort>,
        );
        let diff_ann = DraftAnnotation::new(
            "da-1",
            format!("{DIFF_ANNOTATION_TARGET_PREFIX}thr-q|src/lib.rs|1"),
            0..10,
            "fn main()",
            "检查此处",
        );
        let expected_fp = diff_annotations_fingerprint(std::slice::from_ref(&diff_ann));
        let payload = SendDraftPayload {
            workspace_id: "ws-1".to_owned(),
            thread_id: Some("thr-q".to_owned()),
            remote_host_id: None,
            remote_shared_workspace_id: None,
            content: "queued msg".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            references: Vec::new(),
            annotations: vec![diff_ann],
            images: Vec::new(),
            files: Vec::new(),
            request_next_prompts: false,
            draft_key: "thr-q".to_owned(),
            draft_version: 7,
            submit_source: DraftSubmitSource::Queued {
                queue_item_id: "qi-42".to_owned(),
            },
        };
        h.cx.dispatch(UiIntent::SendDraft(payload.clone()));
        assert_eq!(
            reviewer.seen_context_fp.borrow().as_deref(),
            Some(expected_fp.as_str())
        );
        let pending_req_id =
            h.ui.pending_preflight_review()
                .expect("Loading outcome records pending_preflight_review")
                .request_id;
        let stored_ctx =
            h.ui.preflight_context(pending_req_id)
                .expect("Loading outcome retains PreflightRequestContext");
        assert_eq!(stored_ctx.queue_item_id.as_deref(), Some("qi-42"));
        assert_eq!(stored_ctx.annotations_fingerprint, expected_fp);

        // Once Ready, context is cleaned up after preflight completes.
        reviewer.ready.set(true);
        h.cx.dispatch(UiIntent::SendDraft(payload));
        assert!(h.ui.pending_preflight_review().is_none());

        // 2. P2-05: MarkChangesRead routed via bridge/dispatch marks read on live transport,
        //    and rolls back when disconnected.
        let ws_rev0 = h.ui.signals.workspace_rev.get_untracked();
        let sb_rev0 = h.ui.signals.sidebar_rev.get_untracked();
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::MarkChangesRead {
                thread_id: "thr-q".to_owned(),
            },
        )));
        assert!(!h.ui.model.borrow().threads[0].has_unread_changes);
        assert!(h.ui.signals.workspace_rev.get_untracked() > ws_rev0);
        assert!(h.ui.signals.sidebar_rev.get_untracked() > sb_rev0);

        // Re-arm unread and simulate disconnected transport -> must roll back!
        h.ui.model.borrow_mut().threads[0].has_unread_changes = true;
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Err(CommandSendError::Disconnected)));
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::MarkChangesRead {
                thread_id: "thr-q".to_owned(),
            },
        )));
        assert!(
            h.ui.model.borrow().threads[0].has_unread_changes,
            "disconnected MarkChangesRead must roll back optimistic read flag"
        );
    });
}

#[test]
fn p1_14_palette_a_b_a_single_consumption_and_sidebar_error_zero_crosstalk() {
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/p114"));
    store.active_workspace_id = "ws-1".to_owned();
    store.threads.push(sample_thread(
        "thr-base",
        "ws-1",
        "初始会话",
        HarnessKind::Codex,
    ));

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);

        // 1. First query "A" succeeds and is consumed once (`last_consumed_result_seq = 1`).
        let base_g0 = h.ui.search_coordinator.borrow().palette_generation;
        state.palette.borrow_mut().query = "A".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting_with_base("A".to_owned(), 0, base_g0);
        dispatch_palette_search(&h.cx, &state, "A".to_owned(), 0);
        deliver_core_event(
            &h.ui,
            CoreEvent::SearchResults(ThreadSearchPage {
                query: "A".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: PALETTE_SEARCH_PAGE_SIZE,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-old-A",
                    "ws-1",
                    "旧 A 结果",
                    HarnessKind::Codex,
                )],
                results: vec![ThreadSearchResult {
                    thread_id: "thr-old-A".to_owned(),
                    title_matched: true,
                    title_highlights: Vec::new(),
                    body_hit: None,
                    body_match_count: 0,
                }],
            }),
        );
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(state.palette.borrow().threads[0].id, "thr-old-A");
        assert_eq!(state.palette.borrow().last_consumed_result_seq, 1);

        // 2. User edits A -> B -> A (still in debounce / not yet dispatched).
        let base_g1 = h.ui.search_coordinator.borrow().palette_generation;
        state.palette.borrow_mut().query = "B".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting_with_base("B".to_owned(), 0, base_g1);
        state.palette.borrow_mut().query = "A".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting_with_base("A".to_owned(), 0, base_g1);

        // 3. Interleave Sidebar search success + overlay resync + Sidebar search error!
        h.cx.dispatch(UiIntent::SearchThreads {
            consumer: SearchConsumer::Sidebar,
            query: "side-ok".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 50,
        });
        deliver_core_event(
            &h.ui,
            CoreEvent::SearchResults(ThreadSearchPage {
                query: "side-ok".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: 50,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-side-hit",
                    "ws-1",
                    "侧栏命中",
                    HarnessKind::Pi,
                )],
                results: Vec::new(),
            }),
        );
        // Trigger overlay resync while old A is still sitting in `palette_search_results`.
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            state.palette.borrow().awaiting_request.is_some(),
            "cached old A result MUST NEVER prematurely satisfy new A awaiting_request"
        );

        // Now Sidebar fails with SearchThreads error -> must land ONLY in sidebar_search_error.
        h.cx.dispatch(UiIntent::SearchThreads {
            consumer: SearchConsumer::Sidebar,
            query: "side-bad".to_owned(),
            inbox_only: false,
            page: 0,
            page_size: 50,
        });
        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "SearchThreads".to_owned(),
                message: "sidebar fts syntax err".to_owned(),
            },
        );
        assert!(
            h.ui.transient.borrow().sidebar_search_error.is_some(),
            "Sidebar error must be recorded in sidebar_search_error"
        );
        assert!(
            h.ui.transient.borrow().palette_search_error.is_none(),
            "Sidebar error must NOT pollute palette_search_error"
        );
        assert!(state.palette.borrow().search_error.is_none());
        assert!(state.palette.borrow().awaiting_request.is_some());

        // 4. Now new A dispatches and returns distinct result -> consumed once, Sidebar error intact!
        dispatch_palette_search(&h.cx, &state, "A".to_owned(), 0);
        assert!(
            h.ui.transient.borrow().sidebar_search_error.is_some(),
            "dispatching Palette search must NOT clear sidebar_search_error"
        );
        deliver_core_event(
            &h.ui,
            CoreEvent::SearchResults(ThreadSearchPage {
                query: "A".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: PALETTE_SEARCH_PAGE_SIZE,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-new-A",
                    "ws-1",
                    "新 A 结果",
                    HarnessKind::Agy,
                )],
                results: vec![ThreadSearchResult {
                    thread_id: "thr-new-A".to_owned(),
                    title_matched: true,
                    title_highlights: Vec::new(),
                    body_hit: None,
                    body_match_count: 0,
                }],
            }),
        );
        assert!(state.palette.borrow().awaiting_request.is_none());
        assert_eq!(state.palette.borrow().threads[0].id, "thr-new-A");
        assert_eq!(state.palette.borrow().last_consumed_result_seq, 2);
        assert!(
            h.ui.transient.borrow().sidebar_search_error.is_some(),
            "Palette SearchResults must NOT clear sidebar_search_error"
        );
    });
}

#[test]
fn p1_13_p2_04_p2_06_import_disconnect_backpressure_origin_isolation_and_ui_font_floor() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::CommandSendError;
    use workbench_core::model::{ActiveRemoteThreadState, TranscriptPage};
    use workbench_core::peer::RemoteThreadSummary;

    use super::import_modal::ImportOriginTarget;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/p113"));
    store.active_workspace_id = "ws-1".to_owned();
    store.active_thread_id = None; // blank local new-thread draft

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-dc-1",
                    "断连保护测试会话",
                    "/repo/p113",
                    false,
                    None,
                )],
                skipped_count: 1,
                skipped_samples: vec!["corrupt-a.jsonl".to_owned()],
            }),
        );

        // 1. P1-13 Disconnected transport: NEVER latches importing = true; modal remains Esc-closable!
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Err(CommandSendError::Disconnected)));
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-dc-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "disconnected import must NEVER lock modal in importing = true"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_target
                .is_none()
        );
        assert!(handle_import_modal_escape(&h.cx, &state));
        sync_overlay_transitions(&h.cx, &state);
        assert!(!h.ui.overlays.borrow().import_sessions_open);

        // 2. P1-13 Backpressure queued -> cancel exhausted -> terminal failure unlocks modal!
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-bp-1",
                    "背压取消测试会话",
                    "/repo/p113",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-bp-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(
            state.import_sessions.borrow().importing,
            "QueuedBackpressure should enter importing = true while queued"
        );
        // Move queued import into exhausted_backpressure and cancel it.
        let queued = std::mem::take(&mut *h.ui.pending_backpressure.borrow_mut());
        assert!(!queued.is_empty());
        h.ui.exhausted_backpressure.borrow_mut().extend(queued);
        h.cx.dispatch(UiIntent::CancelBackpressuredCommand { index: 0 });
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "cancelling backpressured import must unlock importing = false"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_target
                .is_none()
        );

        // 3. P2-04: Blank local new-thread (`active_thread_id = None`) vs Remote thread
        //    (`active_thread_id = None, active_remote_thread = Some(...)`) strictly isolated!
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        assert!(
            state
                .import_sessions
                .borrow()
                .selected_keys
                .contains(&(HarnessKind::Codex, "ext-bp-1".to_owned())),
            "selection must stay preserved after backpressure cancel for immediate retry"
        );
        submit_import_selected_sessions(&h.cx, &state);
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_target
                .as_ref()
                .is_some_and(|o| !o.is_remote && o.local_thread_id.is_none())
        );

        // User switches to a remote thread (note: `active_thread_id` is STILL `None`!).
        let remote_summary = RemoteThreadSummary {
            host_id: "peer-z".to_owned(),
            shared_workspace_id: "sw-z".to_owned(),
            thread_id: "rem-z".to_owned(),
            title: "远端会话 Z".to_owned(),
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
        let empty_page = TranscriptPage {
            thread_id: "rem-z".to_owned(),
            items: Vec::new(),
            total_items: 0,
            earliest_seq: None,
            latest_seq: None,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };
        h.ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
            "peer-z".to_owned(),
            "Peer Z".to_owned(),
            remote_summary,
            empty_page,
            1,
        ));
        assert!(
            !ImportOriginTarget {
                is_remote: false,
                is_remote_new_draft: false,
                host_id: None,
                shared_workspace_id: None,
                local_thread_id: None,
                batch_seq: 1,
            }
            .matches_current(&h.ui.model.borrow()),
            "blank local origin must NOT match active remote thread"
        );

        let intents_before = h.emitted_intents.borrow().len();
        let mut imported = sample_thread("thr-imp-z", "ws-1", "导入结果", HarnessKind::Codex);
        imported.native_session_id = Some("ext-bp-1".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/p113")],
                imported_threads: vec![imported],
                errors: Vec::new(),
            }),
        );
        assert!(
            h.ui.overlays.borrow().import_sessions_open,
            "switching from blank local to remote must block auto-close & auto-jump"
        );
        assert!(!h.emitted_intents.borrow()[intents_before..].iter().any(
            |i| matches!(i, UiIntent::SelectThread { thread_id, .. } if thread_id == "thr-imp-z")
        ));

        // 4. P1-12: PaletteRow::File dispatches `workspace / preview_artifact`.
        h.cx.dispatch(UiIntent::CloseImportModal);
        sync_overlay_transitions(&h.cx, &state);
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        {
            let mut pal = state.palette.borrow_mut();
            pal.scope = Scope::Workspaces;
            pal.changes = vec![("src/main.rs".to_owned(), "本回合 · +2 −1".to_owned())];
        }
        let file_row = state
            .palette
            .borrow()
            .rows()
            .iter()
            .position(|r| matches!(r, PaletteRow::File(0)))
            .expect("file row must appear in Workspaces scope");
        accept_palette_row(&h.cx, &state, Some(file_row));
        assert!(h.emitted_intents.borrow().iter().any(|i| matches!(
            i,
            UiIntent::Custom {
                domain: "workspace",
                action,
                payload: Some(path),
            } if action == "preview_artifact" && path == "src/main.rs"
        )));

        // 5. P2-06: Import modal Chinese labels ("当前工作区过滤：", "样本：") must strictly use
        //    `ui_font_px` (>= 15px), never combined into a `code_font_px` text call.
        let import_src = include_str!("import_modal.rs");
        assert!(
            !import_src.contains("format!(\"当前工作区过滤："),
            "当前工作区过滤 label must be split out of code_font_px"
        );
        assert!(
            !import_src.contains("format!(\"样本："),
            "样本 label must be split out of code_font_px"
        );
        assert!(import_src.contains("text(\"当前工作区过滤：\")"));
        assert!(import_src.contains("text(\"样本：\")"));
    });
}

#[test]
fn p1_2_import_backpressure_disconnect_atomic_removal_batch_isolation_and_error_unlock() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::CommandSendError;

    use crate::bridge::{MAX_MUTATING_BACKPRESSURE_RETRIES, retry_backpressured_commands};

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/p12"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        // Mode: 0 = Ok(Queued), 1 = Backpressure, 2 = Disconnected
        let mode = Rc::new(Cell::new(1u8));
        let import_sent_count = Rc::new(Cell::new(0usize));
        {
            let mode_c = Rc::clone(&mode);
            let cnt_c = Rc::clone(&import_sent_count);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match mode_c.get() {
                0 => {
                    if matches!(cmd, UiCommand::ImportLocalSessions { .. }) {
                        cnt_c.set(cnt_c.get() + 1);
                    }
                    Ok(SendDisposition::Queued)
                }
                1 => Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                }),
                _ => Err(CommandSendError::Disconnected),
            }));
        }

        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-p12-1",
                    "导入原子性测试会话",
                    "/repo/p12",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-p12-1");

        // 1. Backpressure -> Disconnect must atomically remove queued import and unlock modal,
        //    so reconnecting & retrying sends ONLY 1 import (zero duplicate import!).
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        assert_eq!(h.ui.pending_backpressure.borrow().len(), 1);

        mode.set(2);
        let _ = retry_backpressured_commands(&h.ui);
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            h.ui.pending_backpressure.borrow().is_empty(),
            "disconnect must atomically remove queued ImportLocalSessions"
        );
        assert!(
            !state.import_sessions.borrow().importing,
            "disconnect must unlock import modal"
        );

        mode.set(0);
        submit_import_selected_sessions(&h.cx, &state);
        assert_eq!(retry_backpressured_commands(&h.ui), 0);
        assert_eq!(
            import_sent_count.get(),
            1,
            "retry after disconnect must send exactly 1 import with zero old-queue replay"
        );

        // 2. CoreEvent::Error(ImportLocalSessions) unlocks modal & clears receipt.
        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "ImportLocalSessions".to_owned(),
                message: "sqlite write failed".to_owned(),
            },
        );
        assert!(!state.import_sessions.borrow().importing);
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_target
                .is_none()
        );
        assert!(
            h.ui.transient
                .borrow()
                .last_import_dispatch_receipt
                .is_none(),
            "terminal ImportLocalSessions error must clear last_import_dispatch_receipt"
        );

        // 3. P1-B: Backpressure exhaustion atomically drops ImportLocalSessions (never strands
        //    it in exhausted_backpressure), immediately unlocks importing=false so Esc/close or
        //    retry works cleanly, and retrying sends ONLY 1 new import!
        mode.set(1);
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        for _ in 0..=MAX_MUTATING_BACKPRESSURE_RETRIES {
            let _ = retry_backpressured_commands(&h.ui);
        }
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            h.ui.exhausted_backpressure.borrow().is_empty(),
            "exhausted ImportLocalSessions must be atomically dropped instead of deadlocking modal"
        );
        assert!(
            !state.import_sessions.borrow().importing,
            "exhausted ImportLocalSessions must immediately unlock modal"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert!(
            state
                .import_sessions
                .borrow()
                .import_origin_target
                .is_none()
        );

        // Retry on healthy transport -> sends ONLY 1 new import (total 2 including step 1).
        mode.set(0);
        submit_import_selected_sessions(&h.cx, &state);
        assert_eq!(retry_backpressured_commands(&h.ui), 0);
        assert_eq!(
            import_sent_count.get(),
            2,
            "retry after backpressure exhaustion must send exactly 1 new import"
        );

        // 3b. Historical/manual exhausted old batch A (seq=A) cancellation MUST NEVER clobber
        //     the active newer batch B (seq=B)!
        let batch_b_seq = state
            .import_sessions
            .borrow()
            .import_origin_target
            .as_ref()
            .expect("batch B origin recorded")
            .batch_seq;
        let stale_seq = batch_b_seq.saturating_sub(1).max(1);
        assert!(stale_seq < batch_b_seq);
        h.ui.exhausted_backpressure
            .borrow_mut()
            .push(crate::store::BackpressuredCommand::new(
                UiCommand::ImportLocalSessions {
                    items: Vec::new(),
                    roots: None,
                },
                false,
            ));
        h.ui.transient
            .borrow_mut()
            .exhausted_import_batches
            .push_back(stale_seq);
        h.cx.dispatch(UiIntent::CancelBackpressuredCommand { index: 0 });
        sync_overlay_transitions(&h.cx, &state);
        assert!(h.ui.exhausted_backpressure.borrow().is_empty());
        assert!(
            state.import_sessions.borrow().importing,
            "cancelling stale exhausted batch must NEVER unlock newer active batch B"
        );
        assert_eq!(
            h.ui.transient
                .borrow()
                .last_import_dispatch_receipt
                .as_ref()
                .map(|r| r.seq),
            Some(batch_b_seq)
        );

        // 4. Complete batch B -> subsequent unrelated disconnect must NOT fabricate spurious failure!
        let mut imported = sample_thread("thr-p12-ok", "ws-1", "完成会话", HarnessKind::Codex);
        imported.native_session_id = Some("ext-p12-1".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/p12")],
                imported_threads: vec![imported],
                errors: Vec::new(),
            }),
        );
        assert!(
            h.ui.transient
                .borrow()
                .last_import_dispatch_receipt
                .is_none()
        );
        mode.set(2);
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::ScanLocalSessions { roots: None },
        )));
        assert!(
            h.ui.transient.borrow().import_terminal_failure.is_none(),
            "unrelated disconnect after LocalSessionsImported must never fabricate spurious import failure"
        );
    });
}

#[test]
fn p2_4_and_p2_6_palette_disconnect_error_consumption_and_close_focus_restore() {
    use workbench_core::command::CommandSendError;

    with_test_harness(WorkbenchStore::with_demo_data(), |h| {
        let state = state_for_store(&h.ui);
        let composer_focus_hits = Rc::new(Cell::new(0usize));
        {
            let hits = Rc::clone(&composer_focus_hits);
            h.cx.register_focus_region_consumer(ShellFocusRegion::Composer, move || {
                hits.set(hits.get() + 1);
                true
            });
        }

        // P1-14 / P2-3: `awaiting.dispatched == false` MUST reject consumption even when a fresh
        // result_seq and matching coordinator generation exist.
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        {
            let mut pal = state.palette.borrow_mut();
            pal.query = "debouncing".to_owned();
            pal.mark_awaiting("debouncing".to_owned(), 0);
            let synth_page = ThreadSearchPage {
                query: "debouncing".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: PALETTE_SEARCH_PAGE_SIZE,
                total_matches: 1,
                has_more: false,
                threads: vec![sample_thread(
                    "thr-debounce-block",
                    "ws-1",
                    "防抖期不应提前消费",
                    HarnessKind::Codex,
                )],
                results: vec![ThreadSearchResult {
                    thread_id: "thr-debounce-block".to_owned(),
                    title_matched: true,
                    title_highlights: Vec::new(),
                    body_hit: None,
                    body_match_count: 0,
                }],
            };
            let current_gen = h.ui.search_coordinator.borrow().palette_generation;
            let next_seq = pal.last_consumed_result_seq.saturating_add(1);
            assert!(
                !pal.apply_search_page_with_receipt(
                    &synth_page,
                    next_seq,
                    current_gen,
                    current_gen,
                ),
                "undispatched awaiting_request must strictly reject premature search page consumption"
            );
            assert!(pal.awaiting_request.is_some());
        }

        // P2-4: Dispatched palette search awaiting reply -> transport disconnect writes
        // `palette_search_error` -> `sync_overlay_transitions` clears `awaiting_request` & surfaces error!
        h.cx.dispatch(UiIntent::OpenPalette {
            initial_query: None,
        });
        sync_overlay_transitions(&h.cx, &state);
        state.palette.borrow_mut().query = "dc-query".to_owned();
        state
            .palette
            .borrow_mut()
            .mark_awaiting("dc-query".to_owned(), 0);
        dispatch_palette_search(&h.cx, &state, "dc-query".to_owned(), 0);
        assert!(state.palette.borrow().awaiting_request.is_some());

        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Err(CommandSendError::Disconnected)));
        h.cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::ScanLocalSessions { roots: None },
        )));
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            state.palette.borrow().awaiting_request.is_none(),
            "disconnect-recorded palette_search_error must clear awaiting_request"
        );
        assert!(
            state.palette.borrow().search_error.is_some(),
            "disconnect-recorded palette_search_error must surface in palette.search_error"
        );

        // P2-6: AcceptSelected on a closing command restores workbench focus to Composer.
        on_palette_query_changed(&h.cx, &state, "> 主题".to_owned());
        let hits_before = composer_focus_hits.get();
        assert_eq!(
            handle_palette_key_input(&h.cx, &state, "Enter", false, false, false, None),
            PaletteKeyAction::AcceptSelected
        );
        assert!(!h.ui.overlays.borrow().palette_open);
        assert_eq!(
            composer_focus_hits.get(),
            hits_before + 1,
            "AcceptSelected closing palette must restore focus to live workbench region"
        );
    });
}

#[test]
fn b04_queued_import_behind_manual_blocked_write_head_can_withdraw_after_toast_expires() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::CommandSendError;
    use workbench_core::model::DraftPayload;

    use crate::bridge::dispatch::{
        MAX_MUTATING_BACKPRESSURE_RETRIES, dispatch_core_command, retry_backpressured_commands,
        retry_exhausted_commands,
    };

    use super::import_modal::withdraw_queued_import_from_modal;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/b04"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let mode = Rc::new(Cell::new(1u8)); // 1 = Backpressure, 0 = Ok
        let sent_log = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        {
            let m_c = Rc::clone(&mode);
            let s_c = Rc::clone(&sent_log);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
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

        // 1. Preceding SaveDraft exhausts into exhausted_backpressure, then 5s toast expires/dismisses.
        let _ = dispatch_core_command(
            &h.ui,
            UiCommand::SaveDraft {
                payload: DraftPayload {
                    draft_key: "thr-pre".to_owned(),
                    text: "head write".to_owned(),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    version: 1,
                },
            },
        );
        for _ in 0..=MAX_MUTATING_BACKPRESSURE_RETRIES {
            let _ = retry_backpressured_commands(&h.ui);
        }
        assert!(h.ui.has_manual_blocked_write_head());
        let _ = h.ui.toast.borrow_mut().dismiss();
        assert!(!h.ui.toast.borrow().is_visible());

        // 2. Open import modal, select candidate, submit -> queued behind manual-blocked head!
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-b04-1",
                    "排队撤回测试",
                    "/repo/b04",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-b04-1");
        submit_import_selected_sessions(&h.cx, &state);

        assert!(state.import_sessions.borrow().importing);
        let batch_seq = state
            .import_sessions
            .borrow()
            .import_origin_target
            .as_ref()
            .expect("origin recorded")
            .batch_seq;
        assert!(h.ui.is_import_batch_queued_unaccepted(batch_seq));
        assert!(h.ui.has_manual_blocked_write_head());
        // Even after dismissing any new toast, persistent modal withdraw entry remains reachable!
        let _ = h.ui.toast.borrow_mut().dismiss();
        assert!(!handle_import_modal_escape(&h.cx, &state));

        // 3. Withdraw queued import atomically -> unlocks modal & Esc, keeps SaveDraft in exhausted.
        assert!(withdraw_queued_import_from_modal(&h.cx, &state));
        assert!(!state.import_sessions.borrow().importing);
        assert!(!h.ui.is_import_batch_queued_unaccepted(batch_seq));
        assert!(h.ui.has_manual_blocked_write_head());
        assert_eq!(h.ui.exhausted_backpressure.borrow().len(), 1);
        assert!(handle_import_modal_escape(&h.cx, &state));
        assert!(!h.ui.overlays.borrow().import_sessions_open);

        // 4. Restore transport & retry exhausted SaveDraft -> SaveDraft sends 1 time, withdrawn
        //    import sends ZERO times!
        mode.set(0);
        let _ = retry_exhausted_commands(&h.ui);
        assert_eq!(
            sent_log
                .borrow()
                .iter()
                .filter(|c| matches!(c, UiCommand::SaveDraft { .. }))
                .count(),
            1
        );
        assert_eq!(
            sent_log
                .borrow()
                .iter()
                .filter(|c| matches!(c, UiCommand::ImportLocalSessions { .. }))
                .count(),
            0,
            "withdrawn import MUST NEVER replay when preceding write retries"
        );

        // 5. Reopen & manually submit again -> sends strictly 1 import!
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-b04-1",
                    "排队撤回测试",
                    "/repo/b04",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-b04-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert_eq!(
            sent_log
                .borrow()
                .iter()
                .filter(|c| matches!(c, UiCommand::ImportLocalSessions { .. }))
                .count(),
            1
        );
    });
}

#[test]
fn b05_accepted_import_uncertain_outcome_across_lagged_and_channel_closed() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::collections::BTreeMap;
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::InitialStoreSnapshot;

    use crate::bridge::pump::PumpDriver;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/b05"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let import_sends = Rc::new(Cell::new(0usize));
        let scan_sends = Rc::new(Cell::new(0usize));
        {
            let imp_c = Rc::clone(&import_sends);
            let scn_c = Rc::clone(&scan_sends);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                match cmd {
                    UiCommand::ImportLocalSessions { .. } => imp_c.set(imp_c.get() + 1),
                    UiCommand::ScanLocalSessions { .. } => scn_c.set(scn_c.get() + 1),
                    _ => {}
                }
                Ok(SendDisposition::Queued)
            }));
        }

        // Case (a): Accepted import -> Lagged -> InitialStateLoaded (without LocalSessionsImported)
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-b05-1",
                    "Lagged 丢失回执会话",
                    "/repo/b05",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-b05-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        assert_eq!(import_sends.get(), 1);
        let scans_before_lag = scan_sends.get();

        let mut drv = PumpDriver::new();
        let _ = drv.process_frames(
            &h.ui,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            1,
        );
        let mut landed_thr =
            sample_thread("thr-b05-landed", "ws-1", "已落库会话", HarnessKind::Codex);
        landed_thr.native_session_id = Some("ext-b05-1".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::InitialStateLoaded(InitialStoreSnapshot {
                projects: vec![WorkspaceProject::from_local_path("ws-1", "/repo/b05")],
                threads_page: ThreadSearchPage {
                    query: String::new(),
                    inbox_only: false,
                    threads: vec![landed_thr],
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
        sync_overlay_transitions(&h.cx, &state);

        assert!(
            !state.import_sessions.borrow().importing,
            "Lagged -> InitialStateLoaded MUST unlock accepted import modal"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert!(
            state.import_sessions.borrow().sessions[0].already_imported,
            "uncertain unlock must reconcile already_imported from authoritative snapshot threads"
        );
        assert_eq!(
            import_sends.get(),
            1,
            "uncertain unlock MUST NEVER auto-replay ImportLocalSessions"
        );
        assert_eq!(
            scan_sends.get(),
            scans_before_lag + 1,
            "live transport must trigger read-only ScanLocalSessions reconciliation"
        );
        assert!(handle_import_modal_escape(&h.cx, &state));

        // Case (b): Accepted import -> handle_event_channel_closed -> unlocks without replay!
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-b05-2",
                    "通道关闭会话",
                    "/repo/b05",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-b05-2");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        assert_eq!(import_sends.get(), 2);

        drv.handle_event_channel_closed(&h.ui);
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "event channel close MUST unlock accepted import modal"
        );
        assert_eq!(
            import_sends.get(),
            2,
            "event channel close MUST NEVER auto-replay ImportLocalSessions"
        );
        assert!(handle_import_modal_escape(&h.cx, &state));
    });
}

#[test]
fn n09_import_origin_strictly_distinguishes_local_blank_from_remote_new_draft() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::model::{RemoteNewThreadDraft, ThinkingLevel};

    use super::import_modal::ImportOriginTarget;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/n09"));
    store.active_workspace_id = "ws-1".to_owned();
    store.active_thread_id = None;
    store.active_remote_thread = None;
    store.remote_new_thread_draft = Some(RemoteNewThreadDraft {
        host_id: "peer-n09".to_owned(),
        host_display_name: "Peer N09".to_owned(),
        shared_workspace_id: "sw-alpha".to_owned(),
        workspace_name: "Alpha".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: ThinkingLevel::Medium,
    });

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);

        // 1. Capture origin on remote_new_thread_draft -> switch to local blank -> must NOT match!
        let remote_draft_origin = ImportOriginTarget::capture(&h.ui.model.borrow(), 1);
        assert!(remote_draft_origin.is_remote);
        assert!(remote_draft_origin.is_remote_new_draft);
        assert!(remote_draft_origin.matches_current(&h.ui.model.borrow()));

        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-n09-1",
                    "远端草稿期导入",
                    "/repo/n09",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-n09-1");
        submit_import_selected_sessions(&h.cx, &state);

        // Switch from remote new-thread draft to local blank new-thread draft while importing.
        h.ui.model.borrow_mut().remote_new_thread_draft = None;
        let local_blank_origin = ImportOriginTarget::capture(&h.ui.model.borrow(), 1);
        assert!(!local_blank_origin.is_remote);
        assert!(!local_blank_origin.is_remote_new_draft);
        assert!(!remote_draft_origin.matches_current(&h.ui.model.borrow()));

        let intents_before = h.emitted_intents.borrow().len();
        let mut imported = sample_thread("thr-n09-imp", "ws-1", "导入结果", HarnessKind::Codex);
        imported.native_session_id = Some("ext-n09-1".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/n09")],
                imported_threads: vec![imported],
                errors: Vec::new(),
            }),
        );
        assert!(
            !h.emitted_intents.borrow()[intents_before..]
                .iter()
                .any(|i| matches!(i, UiIntent::SelectThread { .. })),
            "switching from remote_new_thread_draft to local blank must block auto-jump"
        );

        // 2. Reverse & cross-workspace remote_new_thread_draft comparison must also return false!
        h.ui.model.borrow_mut().remote_new_thread_draft = Some(RemoteNewThreadDraft {
            host_id: "peer-n09".to_owned(),
            host_display_name: "Peer N09".to_owned(),
            shared_workspace_id: "sw-beta".to_owned(),
            workspace_name: "Beta".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: ThinkingLevel::Medium,
        });
        assert!(!local_blank_origin.matches_current(&h.ui.model.borrow()));
        assert!(!remote_draft_origin.matches_current(&h.ui.model.borrow()));
    });
}

#[test]
fn c07_accepted_import_unlocks_on_recovery_abort_error_timeout_and_exhaustion_with_late_idempotency()
 {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use std::time::{Duration, Instant};
    use workbench_core::command::{CommandSendError, SequencedEvent};
    use workbench_core::control::SubscriberFrame;

    use crate::bridge::dispatch::{
        MAX_IDEMPOTENT_BACKPRESSURE_RETRIES, dispatch_recovery_command,
        retry_backpressured_commands,
    };
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/c07"));
    store.active_workspace_id = "ws-1".to_owned();
    store.active_thread_id = None;
    store.active_remote_thread = None;

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let bp_mode = Rc::new(Cell::new(false));
        let import_sends = Rc::new(Cell::new(0usize));
        {
            let bp_c = Rc::clone(&bp_mode);
            let imp_c = Rc::clone(&import_sends);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if bp_c.get() && matches!(cmd, UiCommand::LoadInitialState { .. }) {
                    return Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    });
                }
                if matches!(cmd, UiCommand::ImportLocalSessions { .. }) {
                    imp_c.set(imp_c.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
        }

        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &h.ui, None);

        let start_accepted_import = |ext_id: &str| {
            h.cx.dispatch(UiIntent::OpenImportModal);
            sync_overlay_transitions(&h.cx, &state);
            deliver_core_event(
                &h.ui,
                CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                    sessions: vec![sample_discovered(
                        HarnessKind::Codex,
                        ext_id,
                        "恢复中止测试会话",
                        "/repo/c07",
                        false,
                        None,
                    )],
                    skipped_count: 0,
                    skipped_samples: Vec::new(),
                }),
            );
            state
                .import_sessions
                .borrow_mut()
                .toggle_selection(HarnessKind::Codex, ext_id);
            submit_import_selected_sessions(&h.cx, &state);
            assert!(state.import_sessions.borrow().importing);
        };

        // (a) Accepted import -> Lagged -> recovery LoadInitialState Error (channel stays open).
        start_accepted_import("ext-c07-err");
        assert_eq!(import_sends.get(), 1);
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![
                SubscriberFrame::Lagged { missed_from_seq: 1 },
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadInitialState".to_owned(),
                        message: "db busy".to_owned(),
                    },
                }),
            ],
            1,
        );
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "recovery Error(LoadInitialState) MUST unlock accepted import modal"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert_eq!(import_sends.get(), 1, "zero ImportLocalSessions replay");
        assert!(handle_import_modal_escape(&h.cx, &state));

        // (b) Accepted import -> Lagged -> recovery stage timeout (channel stays open).
        start_accepted_import("ext-c07-timeout");
        assert_eq!(import_sends.get(), 2);
        drv.borrow_mut()
            .recovery
            .set_stage_timeout(Duration::from_millis(10));
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Lagged { missed_from_seq: 3 }],
            2,
        );
        let timeout_err = drv
            .borrow_mut()
            .check_recovery_timeout(&h.ui, Instant::now() + Duration::from_secs(1));
        assert!(timeout_err.is_some());
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "recovery stage timeout MUST unlock accepted import modal"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert_eq!(import_sends.get(), 2, "zero ImportLocalSessions replay");
        assert!(handle_import_modal_escape(&h.cx, &state));

        // (c) Accepted import -> Lagged -> recovery LoadInitialState backpressure exhaustion.
        drv.borrow_mut()
            .recovery
            .set_stage_timeout(Duration::from_secs(60));
        start_accepted_import("ext-c07-exhaust");
        assert_eq!(import_sends.get(), 3);
        bp_mode.set(true);
        let lag_out = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Lagged { missed_from_seq: 4 }],
            3,
        );
        for rcmd in lag_out.post_ack_commands {
            let _ = dispatch_recovery_command(&h.ui, rcmd);
        }
        for _ in 0..=MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
            let _ = retry_backpressured_commands(&h.ui);
        }
        bp_mode.set(false);
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().importing,
            "recovery command backpressure exhaustion MUST unlock accepted import modal"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert_eq!(import_sends.get(), 3, "zero ImportLocalSessions replay");

        // Late LocalSessionsImported & Error arriving on the still-live channel after unlock:
        // MUST update idempotently without auto-jumping (even when on local blank target!),
        // without panicking, and without re-locking the modal!
        let intents_before_late = h.emitted_intents.borrow().len();
        let mut late_thr = sample_thread("thr-c07-late", "ws-1", "迟到会话", HarnessKind::Codex);
        late_thr.native_session_id = Some("ext-c07-exhaust".to_owned());
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                imported_count: 1,
                skipped_duplicate_count: 0,
                failed_count: 0,
                created_workspaces: Vec::new(),
                workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/c07")],
                imported_threads: vec![late_thr],
                errors: Vec::new(),
            }),
        );
        assert!(!state.import_sessions.borrow().importing);
        assert!(
            !h.emitted_intents.borrow()[intents_before_late..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::SelectThread { .. } | UiIntent::CloseImportModal
                )),
            "late LocalSessionsImported after uncertain unlock must NOT auto-jump or auto-close"
        );
        deliver_core_event(
            &h.ui,
            CoreEvent::Error {
                operation: "ImportLocalSessions".to_owned(),
                message: "late err".to_owned(),
            },
        );
        assert!(!state.import_sessions.borrow().importing);
        assert!(handle_import_modal_escape(&h.cx, &state));
    });
}

#[test]
fn d12_event_channel_closed_blocks_dead_rescan_on_import_uncertain_unlock() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::bridge::pump::PumpDriver;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/d12"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let scan_sends = Rc::new(Cell::new(0usize));
        {
            let scn_c = Rc::clone(&scan_sends);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::ScanLocalSessions { .. }) {
                    scn_c.set(scn_c.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
        }

        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![sample_discovered(
                    HarnessKind::Codex,
                    "ext-d12-1",
                    "D12 通道关闭会话",
                    "/repo/d12",
                    false,
                    None,
                )],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-d12-1");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        let scans_before_close = scan_sends.get();

        let mut drv = PumpDriver::new();
        drv.handle_event_channel_closed(&h.ui);
        assert!(*h.ui.event_channel_closed.borrow());

        sync_overlay_transitions(&h.cx, &state);
        assert!(!state.import_sessions.borrow().importing);
        assert!(
            !state.import_sessions.borrow().scanning,
            "D12: must NOT leave scanning == true after event channel closed"
        );
        assert_eq!(
            scan_sends.get(),
            scans_before_close,
            "D12: must NOT dispatch ScanLocalSessions after event channel closed"
        );
        assert!(handle_import_modal_escape(&h.cx, &state));
    });
}

#[test]
fn e07_late_uncertain_import_batch_a_never_settles_or_steals_focus_from_active_batch_b() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::SequencedEvent;
    use workbench_core::control::SubscriberFrame;

    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/e07"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &h.ui, None);

        // 1. Open modal, scan, select & accept batch A (`ext-a`).
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(
                        HarnessKind::Codex,
                        "ext-a",
                        "批次 A 会话",
                        "/repo/e07",
                        false,
                        None,
                    ),
                    sample_discovered(
                        HarnessKind::Codex,
                        "ext-b",
                        "批次 B 会话",
                        "/repo/e07",
                        false,
                        None,
                    ),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-a");
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);

        // 2. Lagged + recovery abort unlocks modal into OutcomeUncertain while Core still runs A.
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![
                SubscriberFrame::Lagged { missed_from_seq: 1 },
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadInitialState".to_owned(),
                        message: "db busy".to_owned(),
                    },
                }),
            ],
            1,
        );
        sync_overlay_transitions(&h.cx, &state);
        assert!(!state.import_sessions.borrow().importing);

        // 3. Read-only rescan finishes, user selects & submits new batch B (`ext-b`).
        deliver_core_event(
            &h.ui,
            CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(
                        HarnessKind::Codex,
                        "ext-a",
                        "批次 A 会话",
                        "/repo/e07",
                        false,
                        None,
                    ),
                    sample_discovered(
                        HarnessKind::Codex,
                        "ext-b",
                        "批次 B 会话",
                        "/repo/e07",
                        false,
                        None,
                    ),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            }),
        );
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.selected_keys.clear();
            imp.toggle_selection(HarnessKind::Codex, "ext-b");
        }
        submit_import_selected_sessions(&h.cx, &state);
        assert!(state.import_sessions.borrow().importing);
        let b_origin = state.import_sessions.borrow().import_origin_target.clone();
        assert!(b_origin.is_some());

        // 4. Late LocalSessionsImported for batch A arrives FIRST!
        //    MUST NOT clear B's importing, close modal, jump to thr-a, or consume B's origin!
        let intents_before_late_a = h.emitted_intents.borrow().len();
        let mut thr_a = sample_thread("thr-e07-a", "ws-1", "迟到 A", HarnessKind::Codex);
        thr_a.native_session_id = Some("ext-a".to_owned());
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                    imported_count: 1,
                    skipped_duplicate_count: 0,
                    failed_count: 0,
                    created_workspaces: Vec::new(),
                    workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/e07")],
                    imported_threads: vec![thr_a],
                    errors: Vec::new(),
                }),
            })],
            2,
        );
        assert!(
            state.import_sessions.borrow().importing,
            "E07: late outcome for batch A MUST NOT unlock active batch B"
        );
        assert!(
            h.ui.overlays.borrow().import_sessions_open,
            "E07: late outcome for batch A MUST NOT close modal"
        );
        assert_eq!(
            state.import_sessions.borrow().import_origin_target,
            b_origin,
            "E07: late outcome for batch A MUST preserve batch B's origin snapshot"
        );
        assert!(
            !h.emitted_intents.borrow()[intents_before_late_a..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::CloseImportModal | UiIntent::SelectThread { .. }
                )),
            "E07: late outcome for batch A MUST NOT auto-close or steal focus"
        );

        // 5. Real LocalSessionsImported for batch B arrives -> settles B once, closes & focuses B!
        let intents_before_b = h.emitted_intents.borrow().len();
        let mut thr_b = sample_thread("thr-e07-b", "ws-1", "真实 B", HarnessKind::Codex);
        thr_b.native_session_id = Some("ext-b".to_owned());
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                    imported_count: 1,
                    skipped_duplicate_count: 0,
                    failed_count: 0,
                    created_workspaces: Vec::new(),
                    workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/e07")],
                    imported_threads: vec![thr_b],
                    errors: Vec::new(),
                }),
            })],
            3,
        );
        assert!(!state.import_sessions.borrow().importing);
        assert!(
            h.emitted_intents.borrow()[intents_before_b..]
                .iter()
                .any(|i| matches!(i, UiIntent::CloseImportModal))
        );
        assert!(
            h.emitted_intents.borrow()[intents_before_b..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::SelectThread {
                        host_id: None,
                        thread_id,
                        ..
                    } if thread_id == "thr-e07-b"
                )),
            "E07: genuine batch B outcome must focus thr-e07-b"
        );
    });
}

#[test]
fn f11_event_channel_closed_blocks_reopen_scan_and_manual_rescan() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::bridge::pump::PumpDriver;

    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/f11"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        let scan_sends = Rc::new(Cell::new(0usize));
        {
            let scn_c = Rc::clone(&scan_sends);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::ScanLocalSessions { .. }) {
                    scn_c.set(scn_c.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
        }

        let mut drv = PumpDriver::new();
        drv.handle_event_channel_closed(&h.ui);
        assert!(*h.ui.event_channel_closed.borrow());

        // 1. Reopening import modal after event channel closed MUST NOT set scanning or dispatch.
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().scanning,
            "F11: reopening import modal after event channel closed MUST NOT set scanning=true"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert_eq!(
            scan_sends.get(),
            0,
            "F11: reopening import modal after event channel closed MUST send 0 ScanLocalSessions"
        );

        // 2. Manual rescan after event channel closed MUST NOT set scanning or dispatch.
        rescan_local_sessions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().scanning,
            "F11: manual rescan after event channel closed MUST NOT set scanning=true"
        );
        assert!(state.import_sessions.borrow().error_message.is_some());
        assert_eq!(
            scan_sends.get(),
            0,
            "F11: manual rescan after event channel closed MUST send 0 ScanLocalSessions"
        );
    });
}

#[test]
fn g05_g06_g07_h08_import_multibatch_same_batch_backpressure_ambiguity_and_scan_interrupt() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{CommandSendError, SequencedEvent};
    use workbench_core::control::SubscriberFrame;

    use super::import_modal::withdraw_queued_import_from_modal;
    use crate::bridge::dispatch::retry_backpressured_commands;
    use crate::bridge::pump::{PumpDriver, install_driver_recovery_hooks};

    let make_outcome = |tid: &str, ext_id: &str| {
        let mut t = sample_thread(tid, "ws-1", tid, HarnessKind::Codex);
        t.native_session_id = Some(ext_id.to_owned());
        LocalSessionImportOutcome {
            imported_count: 1,
            skipped_duplicate_count: 0,
            failed_count: 0,
            created_workspaces: Vec::new(),
            workspaces: vec![WorkspaceProject::from_local_path("ws-1", "/repo/g05")],
            imported_threads: vec![t],
            errors: Vec::new(),
        }
    };

    // -------------------------------------------------------------------------
    // Part 1 (G05): Same-batch `[A ok, B ok]` AND `[B ok, A ok]` settle ONLY B
    // and navigate strictly to B's thread!
    // -------------------------------------------------------------------------
    for reverse_order in [false, true] {
        let mut store = WorkbenchStore::empty_state();
        store
            .workspaces
            .push(WorkspaceProject::from_local_path("ws-1", "/repo/g05"));
        store.active_workspace_id = "ws-1".to_owned();

        with_test_harness(store, |h| {
            let state = state_for_store(&h.ui);
            *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let drv = Rc::new(RefCell::new(PumpDriver::new()));
            install_driver_recovery_hooks(&drv, &h.ui, None);

            h.cx.dispatch(UiIntent::OpenImportModal);
            sync_overlay_transitions(&h.cx, &state);
            let scan_ab = || LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(HarnessKind::Codex, "ext-a", "A", "/repo/g05", false, None),
                    sample_discovered(HarnessKind::Codex, "ext-b", "B", "/repo/g05", false, None),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            };
            deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_ab()));
            state
                .import_sessions
                .borrow_mut()
                .toggle_selection(HarnessKind::Codex, "ext-a");
            submit_import_selected_sessions(&h.cx, &state);
            assert!(state.import_sessions.borrow().importing);

            // Lagged + recovery abort marks A uncertain and unlocks modal.
            let _ = drv.borrow_mut().process_frames(
                &h.ui,
                vec![
                    SubscriberFrame::Lagged { missed_from_seq: 1 },
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::Error {
                            operation: "LoadInitialState".to_owned(),
                            message: "db busy".to_owned(),
                        },
                    }),
                ],
                1,
            );
            sync_overlay_transitions(&h.cx, &state);
            deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_ab()));

            // Submit accepted batch B (`ext-b`).
            {
                let mut imp = state.import_sessions.borrow_mut();
                imp.selected_keys.clear();
                imp.toggle_selection(HarnessKind::Codex, "ext-b");
            }
            submit_import_selected_sessions(&h.cx, &state);
            assert!(state.import_sessions.borrow().importing);
            assert!(
                state
                    .import_sessions
                    .borrow()
                    .active_import_batch_seq
                    .is_some()
            );

            let intents_before = h.emitted_intents.borrow().len();
            let ev_a = CoreEvent::LocalSessionsImported(make_outcome("thr-g05-a", "ext-a"));
            let ev_b = CoreEvent::LocalSessionsImported(make_outcome("thr-g05-b", "ext-b"));
            let frames = if reverse_order {
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: ev_b,
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: ev_a,
                    }),
                ]
            } else {
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: ev_a,
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: ev_b,
                    }),
                ]
            };
            let _ = drv.borrow_mut().process_frames(&h.ui, frames, 2);

            assert!(!state.import_sessions.borrow().importing);
            assert!(
                state
                    .import_sessions
                    .borrow()
                    .active_import_batch_seq
                    .is_none()
            );
            let new_intents = &h.emitted_intents.borrow()[intents_before..];
            let close_count = new_intents
                .iter()
                .filter(|i| matches!(i, UiIntent::CloseImportModal))
                .count();
            assert_eq!(
                close_count, 1,
                "G05(reverse={reverse_order}): modal must close EXACTLY once for B"
            );
            let selected_tids: Vec<String> = new_intents
                .iter()
                .filter_map(|i| match i {
                    UiIntent::SelectThread { thread_id, .. } => Some(thread_id.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                selected_tids,
                vec!["thr-g05-b".to_owned()],
                "G05(reverse={reverse_order}): must navigate strictly to B's thread, NEVER A"
            );
            // J13: when `[B, A]` arrives in reverse order, late A arrives after B already closed
            // (`modal_importing == false`) and MUST NOT overwrite B's completion toast with
            // `"当前批次仍在导入中"`.
            if reverse_order {
                let toast_msg =
                    h.ui.toast
                        .borrow()
                        .current()
                        .map(|t| t.message.clone())
                        .unwrap_or_default();
                assert!(
                    !toast_msg.contains("当前批次仍在导入中"),
                    "J13: late A arriving after B settled must NOT overwrite B's completion toast: {toast_msg}"
                );
            }
        });
    }

    // -------------------------------------------------------------------------
    // Part 2 (G06): B queued in Backpressure (unaccepted) while A is uncertain.
    // A's outcome or error MUST NOT settle B; test BOTH withdraw (0 sends) AND
    // backpressure release (1 send + clean settlement)!
    // -------------------------------------------------------------------------
    for withdraw_b in [true, false] {
        let mut store = WorkbenchStore::empty_state();
        store
            .workspaces
            .push(WorkspaceProject::from_local_path("ws-1", "/repo/g06"));
        store.active_workspace_id = "ws-1".to_owned();

        with_test_harness(store, |h| {
            let state = state_for_store(&h.ui);
            let bp_on = Rc::new(Cell::new(false));
            let b_sends = Rc::new(Cell::new(0usize));
            {
                let bp_c = Rc::clone(&bp_on);
                let bs_c = Rc::clone(&b_sends);
                *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if bp_c.get() {
                        return Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        });
                    }
                    if let UiCommand::ImportLocalSessions { ref items, .. } = cmd
                        && items.iter().any(|it| it.external_session_id == "ext-b")
                    {
                        bs_c.set(bs_c.get() + 1);
                    }
                    Ok(SendDisposition::Queued)
                }));
            }
            let drv = Rc::new(RefCell::new(PumpDriver::new()));
            install_driver_recovery_hooks(&drv, &h.ui, None);

            h.cx.dispatch(UiIntent::OpenImportModal);
            sync_overlay_transitions(&h.cx, &state);
            let scan_ab = || LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(HarnessKind::Codex, "ext-a", "A", "/repo/g06", false, None),
                    sample_discovered(HarnessKind::Codex, "ext-b", "B", "/repo/g06", false, None),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            };
            deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_ab()));
            state
                .import_sessions
                .borrow_mut()
                .toggle_selection(HarnessKind::Codex, "ext-a");
            submit_import_selected_sessions(&h.cx, &state);

            // Mark A uncertain via Lagged + abort.
            let _ = drv.borrow_mut().process_frames(
                &h.ui,
                vec![
                    SubscriberFrame::Lagged { missed_from_seq: 1 },
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::Error {
                            operation: "LoadInitialState".to_owned(),
                            message: "busy".to_owned(),
                        },
                    }),
                ],
                1,
            );
            sync_overlay_transitions(&h.cx, &state);
            deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_ab()));

            // Submit B while backpressure is armed -> B is queued UNACCEPTED!
            bp_on.set(true);
            {
                let mut imp = state.import_sessions.borrow_mut();
                imp.selected_keys.clear();
                imp.toggle_selection(HarnessKind::Codex, "ext-b");
            }
            submit_import_selected_sessions(&h.cx, &state);
            let b_seq = state
                .import_sessions
                .borrow()
                .active_import_batch_seq
                .expect("B active_import_batch_seq");
            assert!(h.ui.is_import_batch_queued_unaccepted(b_seq));
            let b_origin = state.import_sessions.borrow().import_origin_target.clone();

            // A's late outcome (when withdraw_b) or A's late error (when !withdraw_b) arrives
            // while B is still queued unaccepted -> MUST NOT unlock/settle/jump B!
            let intents_before_a = h.emitted_intents.borrow().len();
            let ev_a = if withdraw_b {
                CoreEvent::LocalSessionsImported(make_outcome("thr-g06-a", "ext-a"))
            } else {
                CoreEvent::Error {
                    operation: "ImportLocalSessions".to_owned(),
                    message: "late A error".to_owned(),
                }
            };
            let _ = drv.borrow_mut().process_frames(
                &h.ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: ev_a,
                })],
                2,
            );
            assert!(
                state.import_sessions.borrow().importing,
                "G06: late A event MUST NOT unlock queued-unaccepted B"
            );
            assert_eq!(
                state.import_sessions.borrow().active_import_batch_seq,
                Some(b_seq)
            );
            assert_eq!(
                state.import_sessions.borrow().import_origin_target,
                b_origin
            );
            assert!(h.ui.is_import_batch_queued_unaccepted(b_seq));
            assert!(
                !h.emitted_intents.borrow()[intents_before_a..]
                    .iter()
                    .any(|i| matches!(
                        i,
                        UiIntent::CloseImportModal | UiIntent::SelectThread { .. }
                    ))
            );

            if withdraw_b {
                assert!(withdraw_queued_import_from_modal(&h.cx, &state));
                assert!(!state.import_sessions.borrow().importing);
                bp_on.set(false);
                let _ = retry_backpressured_commands(&h.ui);
                assert_eq!(b_sends.get(), 0, "G06: withdrawn B must have 0 sends");
            } else {
                bp_on.set(false);
                let sent = retry_backpressured_commands(&h.ui);
                assert_eq!(sent, 1);
                assert_eq!(b_sends.get(), 1, "G06: released B must send EXACTLY once");
                let intents_before_b = h.emitted_intents.borrow().len();
                let _ = drv.borrow_mut().process_frames(
                    &h.ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: CoreEvent::LocalSessionsImported(make_outcome("thr-g06-b", "ext-b")),
                    })],
                    3,
                );
                assert!(!state.import_sessions.borrow().importing);
                assert!(
                    h.emitted_intents.borrow()[intents_before_b..]
                        .iter()
                        .any(|i| matches!(i, UiIntent::SelectThread { thread_id, .. } if thread_id == "thr-g06-b"))
                );
            }
        });
    }

    // -------------------------------------------------------------------------
    // Part 2b (J10): Non-uncertain Core-accepted old batch A (`ActiveBatch`) completes while
    // newer batch B is queued unaccepted in backpressure -> B's `last_import_dispatch_receipt`
    // MUST remain completely intact!
    // -------------------------------------------------------------------------
    {
        let mut store = WorkbenchStore::empty_state();
        store
            .workspaces
            .push(WorkspaceProject::from_local_path("ws-1", "/repo/j10"));
        store.active_workspace_id = "ws-1".to_owned();

        with_test_harness(store, |h| {
            let state = state_for_store(&h.ui);
            let bp_on = Rc::new(Cell::new(false));
            {
                let bp_c = Rc::clone(&bp_on);
                *h.ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if bp_c.get() {
                        return Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        });
                    }
                    Ok(SendDisposition::Queued)
                }));
            }
            let drv = Rc::new(RefCell::new(PumpDriver::new()));
            install_driver_recovery_hooks(&drv, &h.ui, None);

            h.cx.dispatch(UiIntent::OpenImportModal);
            sync_overlay_transitions(&h.cx, &state);
            let scan_ab = LocalSessionScanSummary {
                sessions: vec![
                    sample_discovered(HarnessKind::Codex, "ext-a", "A", "/repo/j10", false, None),
                    sample_discovered(HarnessKind::Codex, "ext-b", "B", "/repo/j10", false, None),
                ],
                skipped_count: 0,
                skipped_samples: Vec::new(),
            };
            deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_ab));

            // 1. Accept A directly as a non-uncertain `ActiveBatch`.
            state
                .import_sessions
                .borrow_mut()
                .toggle_selection(HarnessKind::Codex, "ext-a");
            submit_import_selected_sessions(&h.cx, &state);
            assert!(
                h.ui.transient
                    .borrow()
                    .accepted_import_batches
                    .iter()
                    .any(|b| !b.marked_uncertain)
            );

            // 2. Unlock modal client-side to queue newer batch B under backpressure while A is still
            //    tracked as non-uncertain `ActiveBatch`.
            bp_on.set(true);
            {
                let mut imp = state.import_sessions.borrow_mut();
                imp.importing = false;
                imp.active_import_batch_seq = None;
                imp.selected_keys.clear();
                imp.toggle_selection(HarnessKind::Codex, "ext-b");
            }
            submit_import_selected_sessions(&h.cx, &state);
            let b_seq = state
                .import_sessions
                .borrow()
                .active_import_batch_seq
                .expect("J10: queued B seq");
            assert!(h.ui.is_import_batch_queued_unaccepted(b_seq));
            let receipt_before = h.ui.transient.borrow().last_import_dispatch_receipt.clone();
            assert_eq!(receipt_before.as_ref().map(|r| r.seq), Some(b_seq));

            // 3. A's completion (`ActiveBatch`) arrives while B is still queued unaccepted ->
            //    `last_import_dispatch_receipt` for B MUST remain intact!
            let _ = drv.borrow_mut().process_frames(
                &h.ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::LocalSessionsImported(make_outcome("thr-j10-a", "ext-a")),
                })],
                1,
            );
            assert_eq!(
                h.ui.transient.borrow().last_import_dispatch_receipt,
                receipt_before,
                "J10: completing non-uncertain ActiveBatch A must preserve queued B's last_import_dispatch_receipt"
            );
            assert!(h.ui.is_import_batch_queued_unaccepted(b_seq));
            assert!(state.import_sessions.borrow().importing);
        });
    }

    // -------------------------------------------------------------------------
    // Part 3 (G07 + H08): Three-batch sequence A(1: ext-a) -> B(2: ext-b1,b2) error ->
    // C(1: ext-c) -> A late ok -> C real ok, PLUS H08 in-flight scan channel close!
    // -------------------------------------------------------------------------
    let mut store = WorkbenchStore::empty_state();
    store
        .workspaces
        .push(WorkspaceProject::from_local_path("ws-1", "/repo/g07"));
    store.active_workspace_id = "ws-1".to_owned();

    with_test_harness(store, |h| {
        let state = state_for_store(&h.ui);
        *h.ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let drv = Rc::new(RefCell::new(PumpDriver::new()));
        install_driver_recovery_hooks(&drv, &h.ui, None);

        let scan_all = || LocalSessionScanSummary {
            sessions: vec![
                sample_discovered(HarnessKind::Codex, "ext-a", "A", "/repo/g07", false, None),
                sample_discovered(HarnessKind::Codex, "ext-b1", "B1", "/repo/g07", false, None),
                sample_discovered(HarnessKind::Codex, "ext-b2", "B2", "/repo/g07", false, None),
                sample_discovered(HarnessKind::Codex, "ext-c", "C", "/repo/g07", false, None),
            ],
            skipped_count: 0,
            skipped_samples: Vec::new(),
        };

        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_all()));

        // 1. A(1: ext-a) accepted, then Lagged+abort -> A uncertain.
        state
            .import_sessions
            .borrow_mut()
            .toggle_selection(HarnessKind::Codex, "ext-a");
        submit_import_selected_sessions(&h.cx, &state);
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![
                SubscriberFrame::Lagged { missed_from_seq: 1 },
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "LoadInitialState".to_owned(),
                        message: "lag abort".to_owned(),
                    },
                }),
            ],
            1,
        );
        sync_overlay_transitions(&h.cx, &state);
        deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_all()));

        // 2. B(2: ext-b1, ext-b2) accepted -> Error("ImportLocalSessions") unlocks modal safely
        //    WITHOUT deleting A from candidate pool!
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.selected_keys.clear();
            imp.toggle_selection(HarnessKind::Codex, "ext-b1");
            imp.toggle_selection(HarnessKind::Codex, "ext-b2");
        }
        submit_import_selected_sessions(&h.cx, &state);
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::Error {
                    operation: "ImportLocalSessions".to_owned(),
                    message: "B map read failed".to_owned(),
                },
            })],
            2,
        );
        assert!(!state.import_sessions.borrow().importing);

        // 3. C(1: ext-c) accepted!
        deliver_core_event(&h.ui, CoreEvent::LocalSessionsScanned(scan_all()));
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.selected_keys.clear();
            imp.toggle_selection(HarnessKind::Codex, "ext-c");
        }
        submit_import_selected_sessions(&h.cx, &state);
        let c_seq = state
            .import_sessions
            .borrow()
            .active_import_batch_seq
            .expect("C active_import_batch_seq");
        let c_origin = state.import_sessions.borrow().import_origin_target.clone();

        // 4. Late A(1: ext-a) arrives -> positive key veto rejects C despite count 1 == 1!
        let intents_before_a = h.emitted_intents.borrow().len();
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::LocalSessionsImported(make_outcome("thr-g07-a", "ext-a")),
            })],
            3,
        );
        assert!(
            state.import_sessions.borrow().importing,
            "G07: late A(1: ext-a) MUST NOT mis-settle active C(1: ext-c)"
        );
        assert_eq!(
            state.import_sessions.borrow().active_import_batch_seq,
            Some(c_seq)
        );
        assert_eq!(
            state.import_sessions.borrow().import_origin_target,
            c_origin
        );
        assert!(
            !h.emitted_intents.borrow()[intents_before_a..]
                .iter()
                .any(|i| matches!(
                    i,
                    UiIntent::CloseImportModal | UiIntent::SelectThread { .. }
                ))
        );

        // 5. Real C(1: ext-c) arrives -> settles C ONCE and focuses thr-g07-c!
        let intents_before_c = h.emitted_intents.borrow().len();
        let _ = drv.borrow_mut().process_frames(
            &h.ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::LocalSessionsImported(make_outcome("thr-g07-c", "ext-c")),
            })],
            4,
        );
        assert!(!state.import_sessions.borrow().importing);
        assert!(
            h.emitted_intents.borrow()[intents_before_c..]
                .iter()
                .any(|i| matches!(i, UiIntent::CloseImportModal))
        );
        assert!(h.emitted_intents.borrow()[intents_before_c..].iter().any(
            |i| matches!(i, UiIntent::SelectThread { thread_id, .. } if thread_id == "thr-g07-c")
        ));

        // 6. H08: in-flight scanning interrupted by event-channel closure clears `scanning` and
        //    surfaces explicit interruption error on sync!
        h.cx.dispatch(UiIntent::OpenImportModal);
        sync_overlay_transitions(&h.cx, &state);
        state.import_sessions.borrow_mut().scanning = true;
        drv.borrow_mut().handle_event_channel_closed(&h.ui);
        sync_overlay_transitions(&h.cx, &state);
        assert!(
            !state.import_sessions.borrow().scanning,
            "H08: handle_event_channel_closed must interrupt active local-session scan"
        );
        assert!(
            state
                .import_sessions
                .borrow()
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("中断")),
            "H08: interruption notice must be surfaced in modal"
        );

        // 7. J14: evicting an uncertain batch at capacity 16 clamps `ambiguous_import_terminal_credits`
        //    to at most the remaining uncertain batch count!
        {
            let mut tr = h.ui.transient.borrow_mut();
            tr.accepted_import_batches.clear();
            tr.ambiguous_import_terminal_credits = 16;
            for idx in 1..=16u64 {
                tr.accepted_import_batches
                    .push_back(crate::store::AcceptedImportBatch {
                        seq: 100 + idx,
                        item_count: 1,
                        session_keys: std::collections::BTreeSet::new(),
                        external_ids: std::collections::BTreeSet::new(),
                        marked_uncertain: true,
                    });
            }
        }
        h.ui.mark_import_batch_accepted_with_items(200, &[]);
        {
            let tr = h.ui.transient.borrow();
            let remaining_uncertain = tr
                .accepted_import_batches
                .iter()
                .filter(|b| b.marked_uncertain)
                .count();
            assert_eq!(remaining_uncertain, 15);
            assert!(
                tr.ambiguous_import_terminal_credits <= remaining_uncertain,
                "J14: ambiguous_import_terminal_credits ({}) must be clamped <= remaining_uncertain ({remaining_uncertain})",
                tr.ambiguous_import_terminal_credits
            );
        }
    });
}
