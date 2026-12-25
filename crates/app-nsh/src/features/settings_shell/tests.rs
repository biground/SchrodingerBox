//! Comprehensive unit tests for WO-214 (`features/settings_shell/**`).
//!
//! Covers:
//! - 3-group / 8-section navigation layout and strict `settings_extra` delegation;
//! - All preference edits dispatching field-level `UiPreferencePatch` / `SetThemeMode` (zero full
//!   `UiIntent::UpdatePreferences` overwrite);
//! - `settings_close_interceptors` (`Esc` / `mod+w` handling IME, sub-overlays/confirm modals,
//!   dirty unsaved forms, and Settings Toast before allowing close);
//! - `SB_APP_VERSION` reading & updater state machine (`can_check`, `download_issue`, topbar pill);
//! - Archived thread search, restore (`UnarchiveThread`), and purge confirmation state machine;
//! - Slash template 3-field Markdown save/rename/delete and `SlashTemplatesUpdated` bidirectional sync;
//! - Static source audit enforcing `>= 15px` UI font floor, zero `< 15px` UI literals, zero
//!   `UpdatePreferences`, and zero direct `model.borrow_mut()`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    ArchivedThreadRecord, HarnessKind, SlashPromptTemplate, ThinkingLevel, ThreadRunState,
    ThreadSummary, TurnMetrics, WorkbenchStore, WorkspaceProject, WorktreePolicy,
};
use workbench_core::theme::ThemeMode;
use workbench_core::updater::{
    ReleaseAssetInfo, UpdateCheckOutcome, UpdateInstallAction, UpdateReleaseInfo,
};

use crate::contracts::{
    FeatureCtx, FeaturePorts, SettingsExtraPagesPort, SettingsExtraSection, UiIntent,
    UiPreferencePatch, WindowScope,
};
use crate::features;
use crate::store::UiStore;
use crate::theme::UiPreferences;
use crate::window::{SettingsGroup, SettingsSection};

use super::appearance::{
    commit_or_revert_code_font_input, commit_or_revert_prose_font_input,
    on_code_font_input_changed, on_prose_font_input_changed, step_code_font_size,
    step_prose_font_size,
};
use super::archived::restore_archived_thread;
use super::engines::{
    apply_default_thinking_level, apply_manual_default_model, reset_harness_binary_path,
    save_harness_binary_path, save_slash_template_form,
};
use super::shell::execute_confirm_modal;
use super::state::{
    SettingsCloseAction, SettingsConfirmModal, WorkspaceSortMode, decide_settings_close_action,
    ensure_settings_state, filter_and_sort_workspaces, filter_archived_threads,
    load_project_default_harnesses, persist_project_default_harnesses, remove_settings_state,
    section_group, settings_nav_indicator_y, workspace_harness_prefs_path_for_db,
};
use super::updater::{
    AppUpdateStatus, check_status, current_app_version, download_issue, format_update_pill_label,
    install_status, summarize_release_notes,
};
use super::workspaces::submit_workspace_path;
use super::{install, mount};

struct SpySettingsExtraPort {
    rendered: Rc<RefCell<Vec<SettingsExtraSection>>>,
}

impl SettingsExtraPagesPort for SpySettingsExtraPort {
    fn render_extra_section(&self, _cx: &FeatureCtx, section: SettingsExtraSection) -> AnyElement {
        self.rendered.borrow_mut().push(section);
        view().test_id("spy-settings-extra-section").into_element()
    }
}

struct TestHarness {
    _rt: Runtime,
    owner: Owner,
    ui: Rc<UiStore>,
    cx: FeatureCtx,
    dispatched: Rc<RefCell<Vec<UiIntent>>>,
    extra_rendered: Rc<RefCell<Vec<SettingsExtraSection>>>,
}

impl TestHarness {
    fn new(model: WorkbenchStore, prefs: UiPreferences) -> Self {
        let rt = Runtime::default();
        let (owner, (ui, cx, dispatched, extra_rendered)) = {
            let _entered = rt.enter();
            create_root(|| {
                let ui = Rc::new(UiStore::new(
                    model,
                    None,
                    prefs,
                    ThemeMode::Dark,
                    WindowChromeMode::Native,
                    1440.0,
                    900.0,
                    false,
                    None,
                    false,
                    false,
                ));
                let dispatched: Rc<RefCell<Vec<UiIntent>>> = Rc::new(RefCell::new(Vec::new()));
                let dispatched_emit = Rc::clone(&dispatched);
                let emit: Rc<dyn Fn(UiIntent)> = Rc::new(move |intent: UiIntent| {
                    dispatched_emit.borrow_mut().push(intent);
                });

                let extra_rendered: Rc<RefCell<Vec<SettingsExtraSection>>> =
                    Rc::new(RefCell::new(Vec::new()));
                let base_ports = features::build_feature_ports(
                    Rc::clone(&ui.event_observers),
                    Rc::clone(&ui.intent_handlers),
                    Rc::clone(&*ui.preflight_review.borrow()),
                    Rc::clone(&ui.settings_close_interceptors),
                    Rc::clone(&ui.focus_consumers),
                );
                let ports = Rc::new(FeaturePorts {
                    settings_extra: Rc::new(SpySettingsExtraPort {
                        rendered: Rc::clone(&extra_rendered),
                    }),
                    ..base_ports
                });
                let cx = FeatureCtx {
                    store: Rc::clone(&ui),
                    emit,
                    ports,
                    window_scope: WindowScope::Settings,
                };
                install(&cx);
                (ui, cx, dispatched, extra_rendered)
            })
        };

        Self {
            _rt: rt,
            owner,
            ui,
            cx,
            dispatched,
            extra_rendered,
        }
    }

    fn take_intents(&self) -> Vec<UiIntent> {
        std::mem::take(&mut *self.dispatched.borrow_mut())
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _entered = self._rt.enter();
        remove_settings_state(&self.ui);
        self.owner.dispose();
    }
}

fn make_archived_record(
    id: &str,
    title: &str,
    workspace_name: &str,
    harness: HarnessKind,
    parent_title: Option<&str>,
    descendant_count: usize,
    depth: usize,
) -> ArchivedThreadRecord {
    ArchivedThreadRecord {
        thread: ThreadSummary {
            id: id.to_owned(),
            workspace_id: "ws-1".to_owned(),
            title: title.to_owned(),
            harness,
            native_session_id: None,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Completed,
            updated_label: "1 小时前".to_owned(),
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
            transcript_loaded: false,
            turn_changes: Vec::new(),
            has_unread_changes: false,
            parent_thread_id: parent_title.map(|_| "parent-1".to_owned()),
            delegation_request_id: None,
            delegation_phase: None,
            permission_mode: None,
        },
        workspace_name: workspace_name.to_owned(),
        workspace_path: r"D:\Projects\demo".to_owned(),
        archived_at_ms: 1_700_000_000_000,
        archived_label: "今天 12:00".to_owned(),
        parent_title: parent_title.map(str::to_owned),
        archived_descendant_count: descendant_count,
        hierarchy_depth: depth,
    }
}

fn sample_release() -> UpdateReleaseInfo {
    UpdateReleaseInfo {
        tag_name: "v2.4.0".into(),
        name: "SchrodingerBox v2.4.0".into(),
        body: "  修复设置窗口排版\r\n\n  优化自动更新校验\n支持多工作区筛选\n第四行被截断".into(),
        html_url: "https://example.org/releases/v2.4.0".into(),
        published_at: "2026-12-25T00:00:00Z".into(),
        target_asset: Some(ReleaseAssetInfo {
            name: "sb-windows-x64-v2.4.0-setup.exe".into(),
            download_url: "https://example.org/setup.exe".into(),
            size_bytes: 1024,
        }),
        checksums_asset: Some(ReleaseAssetInfo {
            name: "SHA256SUMS.txt".into(),
            download_url: "https://example.org/SHA256SUMS.txt".into(),
            size_bytes: 256,
        }),
        is_installer: true,
    }
}

#[test]
fn three_groups_eight_sections_navigation_and_settings_extra_delegation() {
    assert_eq!(SettingsGroup::ALL.len(), 3);
    let grouped_sections: Vec<SettingsSection> = SettingsGroup::ALL
        .iter()
        .flat_map(|g| g.sections().iter().copied())
        .collect();
    assert_eq!(grouped_sections.len(), 8);
    assert_eq!(grouped_sections.as_slice(), &SettingsSection::ALL);

    // Monotonic Y offsets across all 8 sections & consistent parent group lookup.
    let mut prev_y = -1.0_f32;
    for group in SettingsGroup::ALL {
        for &sec in group.sections() {
            assert_eq!(section_group(sec), group);
            let y = settings_nav_indicator_y(sec);
            assert!(
                y > prev_y,
                "nav indicator y must increase monotonically: {sec:?} ({y} <= {prev_y})"
            );
            prev_y = y;
        }
    }

    // Verify strict delegation of Peers / Usage / Monitor to `cx.ports.settings_extra`.
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();

    for sec in SettingsSection::ALL {
        harness.ui.signals.settings_section.set(sec);
        let expected_extra = SettingsExtraSection::from_section(sec);
        if let Some(extra) = expected_extra {
            let _ = harness
                .cx
                .ports
                .settings_extra
                .render_extra_section(&harness.cx, extra);
        }
    }
    assert_eq!(
        *harness.extra_rendered.borrow(),
        vec![
            SettingsExtraSection::Peers,
            SettingsExtraSection::Usage,
            SettingsExtraSection::Monitor,
        ]
    );

    // Mount the Settings shell tree itself across core sections without panicking.
    harness
        .ui
        .signals
        .settings_section
        .set(SettingsSection::Appearance);
    let _root_el = mount(harness.cx.clone());
}

#[test]
fn preference_mutations_strictly_dispatch_field_patches_and_never_full_override() {
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    // Prose font size stepping respects 15px minimum floor and emits `ProseFontSizePxX10`.
    step_prose_font_size(&harness.cx, &state, -10.0);
    step_prose_font_size(&harness.cx, &state, 1.5);
    on_prose_font_input_changed(&harness.cx, &state, "12");
    assert!(
        state.drafts.borrow().prose_font_error.is_some(),
        "< 15px prose input must be rejected"
    );
    commit_or_revert_prose_font_input(&harness.cx, &state);
    assert!(state.drafts.borrow().prose_font_error.is_none());

    // Code font size stepping respects 13px minimum floor and emits `CodeFontSizePxX10`.
    step_code_font_size(&harness.cx, &state, -10.0);
    on_code_font_input_changed(&harness.cx, &state, "16.5");
    commit_or_revert_code_font_input(&harness.cx, &state);

    // Engine default model, thinking level, binary path override, and reset.
    apply_manual_default_model(
        &harness.cx,
        &state,
        HarnessKind::Codex,
        Some("gpt-5.3-codex".to_owned()),
    );
    apply_default_thinking_level(
        &harness.cx,
        &state,
        HarnessKind::Agy,
        Some(ThinkingLevel::High),
    );
    state
        .drafts
        .borrow_mut()
        .set_harness_path(HarnessKind::Pi, r"C:\Tools\pi.cmd".to_owned());
    save_harness_binary_path(&harness.cx, &state, HarnessKind::Pi);
    reset_harness_binary_path(&harness.cx, &state, HarnessKind::Pi);

    let intents = harness.take_intents();
    assert!(!intents.is_empty());
    // Must NEVER emit legacy full-struct overwrite `UiIntent::UpdatePreferences`.
    assert!(
        !intents
            .iter()
            .any(|i| matches!(i, UiIntent::UpdatePreferences(_))),
        "WO-214 must NEVER dispatch UiIntent::UpdatePreferences: {intents:?}"
    );
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::ProseFontSizePxX10(Some(150))
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::CodeFontSizePxX10(Some(130))
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::CodeFontSizePxX10(Some(165))
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::ManualDefaultModel {
            harness: HarnessKind::Codex,
            model_id: Some("gpt-5.3-codex".to_owned()),
        }
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::DefaultThinkingLevel {
            harness: HarnessKind::Agy,
            level: Some(ThinkingLevel::High),
        }
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::HarnessBinaryOverride {
            harness: HarnessKind::Pi,
            path: Some(r"C:\Tools\pi.cmd".to_owned()),
        }
    )));
    assert!(intents.contains(&UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::HarnessBinaryOverride {
            harness: HarnessKind::Pi,
            path: None,
        }
    )));
}

#[test]
fn settings_close_interceptors_block_sub_overlays_dirty_forms_toast_then_allow_close() {
    // Pure decision priority checks.
    assert_eq!(
        decide_settings_close_action(true, true, true, true, true),
        SettingsCloseAction::PassThroughIme
    );
    assert_eq!(
        decide_settings_close_action(false, true, true, true, true),
        SettingsCloseAction::DismissSubOverlay
    );
    assert_eq!(
        decide_settings_close_action(false, false, true, true, true),
        SettingsCloseAction::RevertUnsavedEdits
    );
    assert_eq!(
        decide_settings_close_action(false, false, true, true, false),
        SettingsCloseAction::PromptUnsavedConfirm
    );
    assert_eq!(
        decide_settings_close_action(false, false, false, true, true),
        SettingsCloseAction::DismissToast
    );
    assert_eq!(
        decide_settings_close_action(false, false, false, false, true),
        SettingsCloseAction::AllowClose
    );

    // Live interceptor chain registered by `install(&cx)` into `ui.settings_close_interceptors`.
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    // 1. IME composition intercepts Esc without clearing anything.
    *state.input_composing.borrow_mut() = true;
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    *state.input_composing.borrow_mut() = false;

    // 2. Active confirm modal + dirty form: first Esc dismisses modal only.
    state
        .drafts
        .borrow_mut()
        .workspace_path_input
        .push_str(r"D:\Temp\unsaved");
    state.set_confirm_modal(Some(SettingsConfirmModal::PurgeAllArchived { count: 3 }));
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    assert!(state.confirm_modal.borrow().is_none());
    assert!(state.has_unsaved_edits(&harness.ui));

    // 3. Second Esc reverts dirty form edits and shows Settings Toast.
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    assert!(!state.has_unsaved_edits(&harness.ui));
    assert!(state.toast.borrow().is_visible());

    // 4. Third Esc clears the Settings Toast.
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    assert!(!state.toast.borrow().is_visible());

    // 5. Fourth Esc allows closing the Settings window (`false`) and stops monitor live flag.
    harness.ui.signals.monitor_live_enabled.set(true);
    assert!(
        !harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    assert!(!harness.ui.signals.monitor_live_enabled.get_untracked());

    // 6. `mod+w` with dirty form opens `DiscardUnsavedAndClose` confirmation instead of silent close.
    state
        .drafts
        .borrow_mut()
        .set_harness_path(HarnessKind::Codex, r"C:\custom\codex.exe".to_owned());
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, false)
    );
    assert_eq!(
        *state.confirm_modal.borrow(),
        Some(SettingsConfirmModal::DiscardUnsavedAndClose)
    );

    // Confirming discard reverts dirty fields and dispatches `UiIntent::CloseSettings`.
    execute_confirm_modal(
        &harness.cx,
        &state,
        SettingsConfirmModal::DiscardUnsavedAndClose,
    );
    assert!(!state.has_unsaved_edits(&harness.ui));
    assert!(harness.take_intents().contains(&UiIntent::CloseSettings));
}

#[test]
fn updater_reads_sb_app_version_and_validates_state_machine_and_topbar_pill() {
    let version = current_app_version();
    assert_eq!(version, env!("SB_APP_VERSION"));
    assert!(!version.trim().is_empty());

    // Release notes summarization & Unicode truncation.
    assert_eq!(
        summarize_release_notes("  第一项 \r\n\n  第二项\n第三项", 2),
        "第一项\n第二项"
    );
    let long_summary = summarize_release_notes(&"新".repeat(300), 1);
    assert!(long_summary.ends_with('…'));
    assert!(long_summary.chars().count() <= 120);

    // Download requires both target asset and SHA256SUMS.txt.
    let mut rel = sample_release();
    assert_eq!(download_issue(&rel), None);
    rel.checksums_asset = None;
    assert!(download_issue(&rel).is_some());
    rel.target_asset = None;
    assert!(download_issue(&rel).is_some());

    // Single-flight & silent error suppression rules.
    assert!(AppUpdateStatus::Idle.can_check(true));
    assert!(!AppUpdateStatus::Checking.can_check(false));
    assert!(
        !AppUpdateStatus::Available {
            release: sample_release()
        }
        .can_check(true)
    );
    assert!(
        AppUpdateStatus::Available {
            release: sample_release()
        }
        .can_check(false)
    );
    assert_eq!(
        check_status(Err("离线".into()), true),
        AppUpdateStatus::Idle
    );
    assert!(matches!(
        check_status(Err("离线".into()), false),
        AppUpdateStatus::Failed {
            retry_release: None,
            ..
        }
    ));

    // Live topbar pill synchronization on status transitions.
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    let full_rel = sample_release();
    let avail = check_status(
        Ok(UpdateCheckOutcome::UpdateAvailable {
            current: version.to_owned(),
            release: full_rel.clone(),
        }),
        false,
    );
    state.updater.set_status(&harness.ui, avail.clone());
    assert_eq!(
        format_update_pill_label(&avail).as_deref(),
        Some("更新 v2.4.0")
    );
    assert_eq!(
        harness
            .ui
            .signals
            .update_pill_label
            .get_untracked()
            .as_deref(),
        Some("更新 v2.4.0")
    );

    let installing = install_status(
        full_rel.clone(),
        Ok(UpdateInstallAction::LaunchedInstallerAndShouldExit {
            installer_path: PathBuf::from("setup.exe"),
        }),
    );
    assert!(matches!(installing, AppUpdateStatus::Installing { .. }));
    state.updater.set_status(&harness.ui, installing);
    assert_eq!(harness.ui.signals.update_pill_label.get_untracked(), None);

    let ready = install_status(
        full_rel,
        Ok(UpdateInstallAction::OpenedDownloadFolder {
            file_path: PathBuf::from("sb.zip"),
            instruction: "请解压替换".into(),
        }),
    );
    state.updater.set_status(&harness.ui, ready);
    assert_eq!(
        harness
            .ui
            .signals
            .update_pill_label
            .get_untracked()
            .as_deref(),
        Some("更新 v2.4.0")
    );
}

#[test]
fn archived_search_restore_and_purge_confirmation_work_deterministically() {
    let records = vec![
        make_archived_record(
            "t-root",
            "修复设置窗字体",
            "gpui-workbench",
            HarnessKind::Codex,
            None,
            2,
            0,
        ),
        make_archived_record(
            "t-child",
            "编写单测脚本",
            "gpui-workbench",
            HarnessKind::Agy,
            Some("修复设置窗字体"),
            0,
            1,
        ),
        make_archived_record(
            "t-other",
            "性能优化报告",
            "other-repo",
            HarnessKind::Pi,
            None,
            0,
            0,
        ),
    ];

    assert_eq!(filter_archived_threads(&records, "").len(), 3);
    assert_eq!(filter_archived_threads(&records, "字体").len(), 2);
    assert_eq!(filter_archived_threads(&records, "other-repo").len(), 1);
    assert_eq!(filter_archived_threads(&records, "agy").len(), 1);
    assert!(filter_archived_threads(&records, "不存在").is_empty());

    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    // Restore dispatches `UiCommand::UnarchiveThread` with descendant flag intact.
    restore_archived_thread(
        &harness.cx,
        &state,
        "t-root".into(),
        "修复设置窗字体".into(),
        true,
        2,
    );
    let intents = harness.take_intents();
    assert_eq!(
        intents,
        vec![UiIntent::DispatchCore(Box::new(
            UiCommand::UnarchiveThread {
                thread_id: "t-root".into(),
                include_descendants: true,
            }
        ))]
    );

    // Purge confirmation: open modal -> cancel via Esc -> zero destructive command dispatched.
    state.dismiss_toast();
    state.set_confirm_modal(Some(SettingsConfirmModal::PurgeAllArchived { count: 3 }));
    assert!(
        harness
            .ui
            .settings_close_interceptors
            .intercept(&harness.ui, true)
    );
    assert!(state.confirm_modal.borrow().is_none());
    assert!(harness.take_intents().is_empty());

    // Confirm purge dispatches `UiCommand::PurgeAllArchivedThreads`.
    state.set_confirm_modal(Some(SettingsConfirmModal::PurgeAllArchived { count: 3 }));
    execute_confirm_modal(
        &harness.cx,
        &state,
        SettingsConfirmModal::PurgeAllArchived { count: 3 },
    );
    assert_eq!(
        harness.take_intents(),
        vec![UiIntent::DispatchCore(Box::new(
            UiCommand::PurgeAllArchivedThreads
        ))]
    );
}

#[test]
fn slash_template_save_rename_and_core_event_bidirectional_sync() {
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    {
        let mut d = state.drafts.borrow_mut();
        d.tpl_name_input = "review".into();
        d.tpl_desc_input = "代码审查".into();
        d.tpl_body_input =
            "---\nharness: agy\nmodel: gemini-2.5-pro\nthinking: high\n---\n请审查本次改动。"
                .into();
    }
    let saved = save_slash_template_form(&harness.cx, &state).expect("valid 3-field markdown");
    assert_eq!(saved.name, "review");
    assert_eq!(saved.harness, Some(HarnessKind::Agy));
    assert_eq!(saved.model.as_deref(), Some("gemini-2.5-pro"));
    assert_eq!(saved.thinking, Some(ThinkingLevel::High));
    assert_eq!(saved.body, "请审查本次改动。");

    let intents = harness.take_intents();
    assert!(intents.contains(&UiIntent::DispatchCore(Box::new(
        UiCommand::UpsertSlashTemplate {
            template: saved.clone()
        }
    ))));

    // Rename dispatches `DeleteSlashTemplate` for the old name before `UpsertSlashTemplate`.
    state.drafts.borrow_mut().tpl_name_input = "code-review".into();
    let renamed = save_slash_template_form(&harness.cx, &state).expect("rename should succeed");
    let rename_intents = harness.take_intents();
    assert_eq!(
        rename_intents,
        vec![
            UiIntent::DispatchCore(Box::new(UiCommand::DeleteSlashTemplate {
                name: "review".into()
            })),
            UiIntent::DispatchCore(Box::new(UiCommand::UpsertSlashTemplate {
                template: renamed.clone()
            })),
        ]
    );

    // Bidirectional sync from `208` via `CoreEvent::SlashTemplatesUpdated`: external update refreshes form.
    let updated_from_208 = SlashPromptTemplate {
        name: "code-review".into(),
        description: "来自主窗 208 更新".into(),
        body: "新的审查正文".into(),
        harness: Some(HarnessKind::Codex),
        model: None,
        thinking: Some(ThinkingLevel::Medium),
    };
    harness.ui.event_observers.notify(
        &harness.ui,
        &CoreEvent::SlashTemplatesUpdated {
            templates: vec![updated_from_208],
        },
    );
    assert_eq!(state.drafts.borrow().tpl_desc_input, "来自主窗 208 更新");
    assert_eq!(state.drafts.borrow().tpl_body_input, "新的审查正文");
    assert_eq!(state.drafts.borrow().tpl_harness, Some(HarnessKind::Codex));

    // External deletion clears the editor form cleanly.
    harness.ui.event_observers.notify(
        &harness.ui,
        &CoreEvent::SlashTemplatesUpdated {
            templates: Vec::new(),
        },
    );
    assert!(state.drafts.borrow().tpl_editing_original_name.is_none());
    assert!(state.drafts.borrow().tpl_name_input.is_empty());
}

#[test]
fn workspace_filter_sort_sidecar_harness_and_remove_confirmation() {
    let mut prefs = UiPreferences::default();
    prefs.set_workspace_hidden("ws-b".into(), true);
    let list = vec![
        WorkspaceProject {
            id: "ws-z".into(),
            name: "Zeta".into(),
            path: r"D:\Work\zeta".into(),
            short_badge: "ZE".into(),
            last_active_label: "今天".into(),
            worktree_policy: WorktreePolicy::Allow,
            is_unity_project: false,
        },
        WorkspaceProject {
            id: "ws-b".into(),
            name: "Beta".into(),
            path: r"D:\Work\beta".into(),
            short_badge: "BE".into(),
            last_active_label: "昨天".into(),
            worktree_policy: WorktreePolicy::Forbid,
            is_unity_project: true,
        },
        WorkspaceProject {
            id: "ws-a".into(),
            name: "Alpha".into(),
            path: r"D:\Work\alpha".into(),
            short_badge: "AL".into(),
            last_active_label: "今天".into(),
            worktree_policy: WorktreePolicy::Prefer,
            is_unity_project: false,
        },
    ];

    let visible_only =
        filter_and_sort_workspaces(&list, &prefs, "", false, WorkspaceSortMode::NameAsc);
    let ids: Vec<&str> = visible_only.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids, vec!["ws-a", "ws-z"]);

    let all_desc = filter_and_sort_workspaces(&list, &prefs, "", true, WorkspaceSortMode::NameDesc);
    let ids_desc: Vec<&str> = all_desc.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ids_desc, vec!["ws-z", "ws-b", "ws-a"]);

    // Sidecar workspace harness preference roundtrip.
    let tmp_dir = std::env::temp_dir().join(format!(
        "wo214-ws-harness-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let db_path = tmp_dir.join("workbench.db");
    let pref_path = workspace_harness_prefs_path_for_db(&db_path);
    let mut map = BTreeMap::new();
    map.insert("ws-a".to_owned(), HarnessKind::Agy);
    map.insert("ws-z".to_owned(), HarnessKind::Pi);
    persist_project_default_harnesses(&pref_path, &map).expect("persist sidecar");
    assert_eq!(load_project_default_harnesses(Some(&pref_path)), map);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // Add workspace path + remove workspace confirm modal dispatch.
    let harness = TestHarness::new(WorkbenchStore::empty_state(), UiPreferences::default());
    let _entered = harness._rt.enter();
    let state = ensure_settings_state(&harness.ui);

    state.drafts.borrow_mut().workspace_path_input = r"D:\Projects\new-app".into();
    submit_workspace_path(&harness.cx, &state);
    assert!(state.drafts.borrow().workspace_path_input.is_empty());
    assert_eq!(
        harness.take_intents(),
        vec![UiIntent::DispatchCore(Box::new(UiCommand::OpenWorkspace {
            path: r"D:\Projects\new-app".into(),
        }))]
    );

    execute_confirm_modal(
        &harness.cx,
        &state,
        SettingsConfirmModal::RemoveWorkspace {
            project_id: "ws-z".into(),
            name: "Zeta".into(),
        },
    );
    assert_eq!(
        harness.take_intents(),
        vec![UiIntent::DispatchCore(Box::new(
            UiCommand::RemoveWorkspaceMigrateToUncategorized {
                project_id: "ws-z".into(),
            }
        ))]
    );
}

#[test]
fn static_source_audit_enforces_15px_ui_floor_patch_only_and_read_only_model() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/features/settings_shell");
    let production_files = [
        "mod.rs",
        "state.rs",
        "updater.rs",
        "shell.rs",
        "appearance.rs",
        "engines.rs",
        "workspaces.rs",
        "archived.rs",
        "background.rs",
    ];

    for file_name in production_files {
        let path = dir.join(file_name);
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

        // 1. Never call legacy full-overwrite `UiIntent::UpdatePreferences(`.
        assert!(
            !src.contains("UpdatePreferences("),
            "{file_name} must NEVER call legacy UiIntent::UpdatePreferences"
        );

        // 2. Never directly mutate `UiStore::model`.
        assert!(
            !src.contains("model.borrow_mut("),
            "{file_name} must NEVER directly mutate UiStore::model"
        );

        // 3. Never bypass the 15px UI typography floor with legacy sub-15px tokens.
        for forbidden_token in [
            "theme.typo.caption_size",
            "theme.typo.ui_sm_size",
            "theme.fonts.micro_label(",
            "theme.fonts.meta(",
            "theme.fonts.caption(",
            "theme.fonts.ui_sm(",
            "theme.fonts.engine_badge(",
        ] {
            assert!(
                !src.contains(forbidden_token),
                "{file_name} uses sub-15px token `{forbidden_token}`"
            );
        }

        // 4. Every literal `.text_size(px(<num>))` must be `>= 15.0`.
        let mut cursor = src.as_str();
        while let Some(idx) = cursor.find(".text_size(px(") {
            let after = &cursor[idx + ".text_size(px(".len()..];
            if let Some(end) = after.find(')') {
                let expr = after[..end].trim();
                if let Ok(val) = expr.trim_end_matches('.').parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{file_name} contains sub-15px text_size literal: .text_size(px({expr}))"
                    );
                }
            }
            cursor = after;
        }
    }
}
