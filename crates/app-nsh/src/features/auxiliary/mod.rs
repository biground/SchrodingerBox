//! Stage 2 Slot — `/btw` Side-Explain & Global Scratchpad (`WO-212`).
//!
//! Exclusive writable subtree for WO-212: `crates/app-nsh/src/features/auxiliary/**`.
//! Provides [`AuxSlotPort`] consumed by `211` (`features/workspace`) and installs
//! `aux-212` `CoreEvent` observers, `UiIntent` handlers, and command palette entries.

pub mod btw;
pub mod scratchpad;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;

use crate::contracts::ports::{
    ACTION_DOMAIN_AUXILIARY, ACTION_ENQUEUE_BTW_SELECTION, BtwSelectionPayload,
};
use crate::contracts::{
    AuxSlotPort, FeatureCtx, OverlayDismissTarget, PaletteCommandSpec, RightPanelRoute,
    SessionSubTab, UiIntent, UnfocusedSelectionAction,
};
use crate::store::UiStore;
use crate::theme::ToastTone;

use self::btw::{
    BtwManager, BtwOwnerScope, BtwReplyDisposition, BtwSelectionInput,
    resolve_selection_source_label_for_scope, show_aux_toast, show_aux_toast_returning_id,
};
use self::scratchpad::{
    ComposerContentSnapshot, ScratchpadExternalConflictAction, ScratchpadFlushOutcome,
    ScratchpadManager, ScratchpadPersistence, build_replace_composer_intents, now_epoch_ms,
    schedule_debounced_scratchpad_flush, sync_conflict_overlay_flag,
};

/// Observer / intent-handler registration identifier for WO-212.
pub const AUX_DOMAIN_ID: &str = "aux-212";

/// Combined in-memory controller for `/btw` side-explain and Scratchpad scoped to one `UiStore`.
pub struct AuxController {
    pub btw: BtwManager,
    pub scratchpad: ScratchpadManager,
    /// Structural `/btw` revision (queue mutations, session start/finish/reset, mode/harness
    /// switches). Strictly NEVER bumped by `CoreEvent::BtwExplainDelta` (`P1-15`).
    pub btw_structure_rev: Signal<u64>,
    /// Fine-grained `/btw` streaming delta revision consumed ONLY by the active streaming answer
    /// text leaf (`P1-15`).
    pub btw_stream_rev: Signal<u64>,
    /// Scratchpad-only revision completely decoupled from `/btw` activity (`P1-15`).
    pub scratchpad_rev: Signal<u64>,
    /// Persistent long-lived Owner (anchored to `UiStore::app_owner`) hosting debounced scratchpad
    /// save timers so inner `dynamic` redraws never cancel pending flushes (`P1-08`).
    pub save_owner: Option<Owner>,
    /// Active debounced scratchpad save timer handle (cancelled on reschedule or teardown, `P1-08`).
    pub pending_scratchpad_flush: Option<Spawned<()>>,
}

impl AuxController {
    pub fn new(persistence: ScratchpadPersistence) -> Self {
        Self {
            btw: BtwManager::new(),
            scratchpad: ScratchpadManager::new(persistence),
            btw_structure_rev: signal(0),
            btw_stream_rev: signal(0),
            scratchpad_rev: signal(0),
            save_owner: None,
            pending_scratchpad_flush: None,
        }
    }

    /// Creates a controller whose reactive signals and debounced save timers live under `owner`
    /// (`UiStore::app_owner`, `P1-08`, `P1-15`).
    pub fn new_with_owner(persistence: ScratchpadPersistence, owner: Owner) -> Self {
        let (btw_structure_rev, btw_stream_rev, scratchpad_rev) =
            owner.run(|| (signal(0), signal(0), signal(0)));
        Self {
            btw: BtwManager::new(),
            scratchpad: ScratchpadManager::new(persistence),
            btw_structure_rev,
            btw_stream_rev,
            scratchpad_rev,
            save_owner: Some(owner),
            pending_scratchpad_flush: None,
        }
    }

    /// Bumps the `/btw` structural revision (queue/session boundaries, mode/harness changes).
    pub fn bump_btw_structure(&self) {
        let next = self.btw_structure_rev.get_untracked().saturating_add(1);
        self.btw_structure_rev.set(next);
    }

    /// Bumps ONLY the fine-grained `/btw` streaming delta revision (`P1-15`).
    pub fn bump_btw_stream(&self) {
        let next = self.btw_stream_rev.get_untracked().saturating_add(1);
        self.btw_stream_rev.set(next);
    }

    /// Bumps ONLY the Scratchpad revision (`P1-15`).
    pub fn bump_scratchpad(&self) {
        let next = self.scratchpad_rev.get_untracked().saturating_add(1);
        self.scratchpad_rev.set(next);
    }

    /// Cancels any active debounced scratchpad save timer without touching disk (`P1-08`).
    pub fn cancel_pending_scratchpad_flush(&mut self) {
        if let Some(task) = self.pending_scratchpad_flush.take() {
            task.cancel();
        }
    }
}

impl Drop for AuxController {
    fn drop(&mut self) {
        self.cancel_pending_scratchpad_flush();
        if self.scratchpad.dirty && self.scratchpad.external_conflict.is_none() {
            let _ = self.scratchpad.flush_now(now_epoch_ms());
        }
    }
}

thread_local! {
    static AUX_BY_STORE: RefCell<HashMap<usize, Weak<RefCell<AuxController>>>> =
        RefCell::new(HashMap::new());
}

fn store_key(ui: &UiStore) -> usize {
    std::ptr::from_ref(ui) as usize
}

fn register_controller(ui: &UiStore, ctrl: &Rc<RefCell<AuxController>>) {
    let key = store_key(ui);
    AUX_BY_STORE.with(|map| {
        let mut guard = map.borrow_mut();
        guard.retain(|_, weak| weak.strong_count() > 0);
        guard.insert(key, Rc::downgrade(ctrl));
    });
}

/// Returns the live [`AuxController`] associated with `ui`, if installed.
pub fn controller_for_store(ui: &UiStore) -> Option<Rc<RefCell<AuxController>>> {
    let key = store_key(ui);
    AUX_BY_STORE.with(|map| map.borrow().get(&key).and_then(Weak::upgrade))
}

fn controller_or_lazy_init(ui: &UiStore) -> Rc<RefCell<AuxController>> {
    if let Some(existing) = controller_for_store(ui) {
        return existing;
    }
    let ctrl = Rc::new(RefCell::new(AuxController::new_with_owner(
        ScratchpadPersistence::from_runtime_defaults(),
        ui.app_owner,
    )));
    register_controller(ui, &ctrl);
    ctrl
}

/// One-time root installation hook for WO-212 using runtime persistence defaults.
pub fn install(cx: &FeatureCtx) {
    let _ = install_with_persistence(cx, ScratchpadPersistence::from_runtime_defaults());
}

/// Installs WO-212's observer, intent handler, and executable palette commands with an explicit
/// [`ScratchpadPersistence`] backend (used by both [`install`] and isolated unit tests).
pub fn install_with_persistence(
    cx: &FeatureCtx,
    persistence: ScratchpadPersistence,
) -> Rc<RefCell<AuxController>> {
    let ctrl = Rc::new(RefCell::new(AuxController::new_with_owner(
        persistence,
        cx.store.app_owner,
    )));
    register_controller(&cx.store, &ctrl);

    // P1-08: flush any dirty scratchpad notes and cancel pending debounce timers before shutdown.
    {
        let ctrl_weak = Rc::downgrade(&ctrl);
        let shutdown_sig = cx.store.signals.shutdown_closing;
        cx.store.app_owner.run(move || {
            effect(move || {
                if shutdown_sig.get()
                    && let Some(ctrl_rc) = ctrl_weak.upgrade()
                    && let Ok(mut guard) = ctrl_rc.try_borrow_mut()
                {
                    guard.cancel_pending_scratchpad_flush();
                    if guard.scratchpad.dirty && guard.scratchpad.external_conflict.is_none() {
                        let _ = guard.scratchpad.flush_now(now_epoch_ms());
                        guard.bump_scratchpad();
                    }
                }
            });
        });
    }

    // Register read-only CoreEvent observer for `/btw` replies with strict
    // `(request_id, host_id, thread_id)` verification and delta-level signal isolation (`P1-15`).
    let ctrl_obs = Rc::clone(&ctrl);
    cx.register_event_observer(AUX_DOMAIN_ID, move |_ui: &UiStore, event: &CoreEvent| {
        match event {
            CoreEvent::BtwExplainDelta { .. } => {
                let applied = {
                    let mut guard = ctrl_obs.borrow_mut();
                    matches!(
                        guard.btw.observe_core_event(event),
                        Some(BtwReplyDisposition::Applied { .. })
                    )
                };
                if applied {
                    // P1-15: streaming delta ONLY bumps `btw_stream_rev`, NEVER `btw_structure_rev`
                    // or `scratchpad_rev`.
                    ctrl_obs.borrow().bump_btw_stream();
                }
            }
            CoreEvent::BtwExplainFinished { .. } => {
                let applied = {
                    let mut guard = ctrl_obs.borrow_mut();
                    matches!(
                        guard.btw.observe_core_event(event),
                        Some(BtwReplyDisposition::Applied { .. })
                    )
                };
                if applied {
                    ctrl_obs.borrow().bump_btw_structure();
                }
            }
            _ => {}
        }
    });

    // Register Stage 2 intent handler for `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION`,
    // `TriggerSelectionAction(SendToBtw)`, `DismissOverlay(ScratchpadConflict)`,
    // `UiIntent::Custom { domain: "aux-212", .. }`, and `domain: "palette"` `aux.*` compatibility.
    let ctrl_intent = Rc::clone(&ctrl);
    let emit = Rc::clone(&cx.emit);
    cx.register_intent_handler(AUX_DOMAIN_ID, move |ui: &UiStore, intent: &UiIntent| {
        handle_aux_intent(ui, intent, &ctrl_intent, &emit)
    });

    // Register executable command palette entries for `213` (`P1-12`).
    for spec in aux_palette_commands() {
        let cmd_id = spec.id;
        cx.ports
            .palette_commands
            .register_with_handler(spec, move |exec_cx| {
                let _ = execute_aux_palette_command(exec_cx, cmd_id);
            });
    }

    ctrl
}

/// Static command palette entries owned by WO-212 (`features/auxiliary`).
pub fn aux_palette_commands() -> [PaletteCommandSpec; 3] {
    [
        PaletteCommandSpec {
            id: "aux.open_btw",
            title: "打开 /btw 旁白解释面板",
            subtitle: "独立只读旁白解释队列与会话（不污染主会话）",
            category: "辅助工具",
            shortcut_hint: Some("B"),
            keywords: &["btw", "explain", "旁白", "解释", "side"],
        },
        PaletteCommandSpec {
            id: "aux.open_scratchpad",
            title: "打开全局草稿纸",
            subtitle: "跨会话持久草稿纸与附件暂存",
            category: "辅助工具",
            shortcut_hint: None,
            keywords: &["scratchpad", "draft", "草稿纸", "便签"],
        },
        PaletteCommandSpec {
            id: "aux.save_composer_to_scratchpad",
            title: "保存当前输入框到全局草稿纸",
            subtitle: "将当前主输入框正文与附件转存到全局草稿纸并清空输入框",
            category: "辅助工具",
            shortcut_hint: None,
            keywords: &["scratchpad", "save", "draft", "保存草稿"],
        },
    ]
}

/// Executes one of the 3 registered `aux.*` command palette actions (`P1-12`).
pub fn execute_aux_palette_command(cx: &FeatureCtx, id: &str) -> bool {
    let ctrl = controller_or_lazy_init(&cx.store);
    match id {
        "aux.open_btw" => handle_custom_aux_action(&cx.store, "open_btw", None, &ctrl, &cx.emit),
        "aux.open_scratchpad" => {
            handle_custom_aux_action(&cx.store, "open_scratchpad", None, &ctrl, &cx.emit)
        }
        "aux.save_composer_to_scratchpad" => handle_custom_aux_action(
            &cx.store,
            "save_composer_to_scratchpad",
            None,
            &ctrl,
            &cx.emit,
        ),
        _ => false,
    }
}

fn open_aux_right_route(ui: &UiStore, emit: &Rc<dyn Fn(UiIntent)>, route: RightPanelRoute) {
    emit(UiIntent::OpenRightRoute(route));
    let next_aux = ui.signals.aux_rev.get_untracked().saturating_add(1);
    ui.signals.aux_rev.set(next_aux);
}

fn resolve_scope_from_btw_payload(
    model: &workbench_core::model::WorkbenchStore,
    payload: &BtwSelectionPayload,
) -> BtwOwnerScope {
    let host_clean = payload
        .host_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sw_clean = payload
        .shared_workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tid_clean = payload
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (host_clean, tid_clean) {
        (Some(host), Some(tid)) => {
            let label = model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == host && r.summary.thread_id == tid)
                .map(|r| r.summary.title.clone())
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    model
                        .remote_host_states
                        .get(host)
                        .and_then(|hs| hs.threads.iter().find(|t| t.thread_id == tid))
                        .map(|t| t.title.clone())
                        .filter(|t| !t.trim().is_empty())
                })
                .unwrap_or_else(|| format!("远端 {tid}"));
            BtwOwnerScope::remote_thread(host, tid, label)
        }
        (Some(host), None) => {
            if let Some(sw) = sw_clean {
                BtwOwnerScope::remote_new_thread(host, sw)
            } else {
                BtwOwnerScope::from_store(model)
            }
        }
        (None, Some(tid)) => {
            let label = model
                .threads
                .iter()
                .find(|t| t.id == tid)
                .or_else(|| {
                    model
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == tid)
                })
                .map(|t| t.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("会话 {tid}"));
            BtwOwnerScope::local_thread(tid, label)
        }
        (None, None) => BtwOwnerScope::from_store(model),
    }
}

fn enqueue_btw_selection_payload(
    ui: &UiStore,
    payload: Option<&str>,
    ctrl: &Rc<RefCell<AuxController>>,
    emit: &Rc<dyn Fn(UiIntent)>,
) -> bool {
    let Some(raw) = payload else {
        return false;
    };

    let (scope, sel) = {
        let model = ui.model.borrow();
        if let Some(decoded) = BtwSelectionPayload::decode(raw) {
            let item_id = decoded.item_id.trim();
            let quote = decoded.selected_text.trim();
            if item_id.is_empty() || quote.is_empty() || decoded.start_utf16 >= decoded.end_utf16 {
                return false;
            }
            let scope = resolve_scope_from_btw_payload(&model, &decoded);
            let source_label =
                resolve_selection_source_label_for_scope(&model, &scope, item_id, decoded.item_seq);
            let input = BtwSelectionInput {
                target_item_id: item_id.to_owned(),
                source_start: decoded.start_utf16,
                source_end: decoded.end_utf16,
                quote: quote.to_owned(),
                source_label,
                extra_ranges: Vec::new(),
            };
            (scope, input)
        } else if let Some(legacy) = BtwSelectionInput::from_json_str(raw) {
            if legacy.target_item_id.trim().is_empty()
                || legacy.quote.trim().is_empty()
                || legacy.source_start >= legacy.source_end
            {
                return false;
            }
            let scope = BtwOwnerScope::from_store(&model);
            (scope, legacy)
        } else {
            return false;
        }
    };

    let (total, duplicate) = {
        let mut guard = ctrl.borrow_mut();
        let model = ui.model.borrow();
        guard.btw.enqueue_selection(&scope, &model, sel)
    };
    ui.overlays.borrow_mut().has_clearable_selection = false;
    open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
    let msg = if duplicate {
        format!("该片段已在侧栏解释队列中（共 {total} 条）· 尚未发送")
    } else {
        format!("已加入侧栏解释队列（共 {total} 条）· 尚未发送")
    };
    let toast_id = show_aux_toast_returning_id(ui, ToastTone::Info, msg);
    ctrl.borrow_mut().btw.last_enqueue_toast_id = Some(toast_id);
    ctrl.borrow().bump_btw_structure();
    true
}

fn handle_aux_intent(
    ui: &UiStore,
    intent: &UiIntent,
    ctrl: &Rc<RefCell<AuxController>>,
    emit: &Rc<dyn Fn(UiIntent)>,
) -> bool {
    match intent {
        UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::SendToBtw) => {
            // P1-04: NEVER fall back to guessing or collecting the last transcript message when
            // no genuine selection exists. If `207` already handled the selection and dispatched
            // `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION` in this same broadcast,
            // avoid clobbering its enqueue toast or double-consuming.
            let pending_sel = ctrl.borrow_mut().btw.pending_selection.take();

            if let Some(sel) = pending_sel {
                let scope = BtwOwnerScope::from_store(&ui.model.borrow());
                let (total, duplicate) = {
                    let mut guard = ctrl.borrow_mut();
                    let model = ui.model.borrow();
                    guard.btw.enqueue_selection(&scope, &model, sel)
                };
                let toast_msg = if duplicate {
                    format!("该片段已在侧栏解释队列中（共 {total} 条）· 尚未发送")
                } else {
                    format!("已加入侧栏解释队列（共 {total} 条）· 尚未发送")
                };
                ui.overlays.borrow_mut().has_clearable_selection = false;
                open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
                let _ = show_aux_toast(ui, ToastTone::Info, toast_msg);
                ctrl.borrow().bump_btw_structure();
                return true;
            }

            let just_enqueued_by_custom = {
                let last_tid = ctrl.borrow().btw.last_enqueue_toast_id;
                let cur_tid = ui.toast.borrow().current().map(|t| t.id);
                last_tid.is_some()
                    && last_tid == cur_tid
                    && ui.signals.right_panel_open.get_untracked()
                    && ui.signals.right_panel_route.get_untracked()
                        == RightPanelRoute::Session(SessionSubTab::Btw)
            };
            if just_enqueued_by_custom {
                ctrl.borrow_mut().btw.last_enqueue_toast_id = None;
                return true;
            }

            // No real selection present: open `/btw` queue cleanly with an explicit hint and ZERO
            // fabricated message excerpts or network requests.
            let scope = BtwOwnerScope::from_store(&ui.model.borrow());
            {
                let mut guard = ctrl.borrow_mut();
                let sess = guard.btw.ensure_session(&scope);
                sess.mode = btw::BtwPanelMode::Queue;
            }
            ui.overlays.borrow_mut().has_clearable_selection = false;
            open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
            let _ = show_aux_toast(
                ui,
                ToastTone::Info,
                "已打开 /btw 侧栏解释队列 · 当前未选中文本，可先划词收集或直接输入问题",
            );
            ctrl.borrow().bump_btw_structure();
            true
        }
        UiIntent::DismissOverlay(OverlayDismissTarget::ScratchpadConflict) => {
            let open = {
                let mut guard = ctrl.borrow_mut();
                if guard.scratchpad.send_conflict.take().is_some() {
                    guard.bump_scratchpad();
                }
                guard.scratchpad.has_any_conflict_open()
            };
            sync_conflict_overlay_flag(ui, open);
            true
        }
        UiIntent::Custom {
            domain,
            action,
            payload,
        } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
            enqueue_btw_selection_payload(ui, payload.as_deref(), ctrl, emit)
        }
        UiIntent::Custom { domain, action, .. }
            if *domain == "palette" && action.starts_with("aux.") =>
        {
            match action.as_str() {
                "aux.open_btw" => handle_custom_aux_action(ui, "open_btw", None, ctrl, emit),
                "aux.open_scratchpad" => {
                    handle_custom_aux_action(ui, "open_scratchpad", None, ctrl, emit)
                }
                "aux.save_composer_to_scratchpad" => {
                    handle_custom_aux_action(ui, "save_composer_to_scratchpad", None, ctrl, emit)
                }
                _ => false,
            }
        }
        UiIntent::Custom {
            domain,
            action,
            payload,
        } if *domain == AUX_DOMAIN_ID => {
            handle_custom_aux_action(ui, action, payload.as_deref(), ctrl, emit)
        }
        _ => false,
    }
}

fn handle_custom_aux_action(
    ui: &UiStore,
    action: &str,
    payload: Option<&str>,
    ctrl: &Rc<RefCell<AuxController>>,
    emit: &Rc<dyn Fn(UiIntent)>,
) -> bool {
    match action {
        "open_btw" => {
            let scope = BtwOwnerScope::from_store(&ui.model.borrow());
            ctrl.borrow_mut().btw.ensure_session(&scope);
            open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
            ctrl.borrow().bump_btw_structure();
            true
        }
        "enqueue_btw_selection" => enqueue_btw_selection_payload(ui, payload, ctrl, emit),
        "cite_btw_conclusion" => {
            let owner_key = resolve_btw_action_owner_key(ui, payload, ctrl);
            let intent = ctrl
                .borrow_mut()
                .btw
                .build_cite_conclusion_intent(&owner_key);
            if let Some(intent) = intent {
                emit(intent);
                let _ = show_aux_toast(
                    ui,
                    ToastTone::Success,
                    "已将旁白结论作为引用加入原会话输入框",
                );
                true
            } else {
                let _ = show_aux_toast(ui, ToastTone::Info, "暂无可引用的旁白结论");
                true
            }
        }
        "insert_btw_conclusion_text" => {
            let owner_key = resolve_btw_action_owner_key(ui, payload, ctrl);
            let intent = {
                let guard = ctrl.borrow();
                let model = ui.model.borrow();
                guard
                    .btw
                    .build_insert_conclusion_text_intent(&owner_key, &model)
            };
            if let Some(intent) = intent {
                emit(intent);
                let _ = show_aux_toast(ui, ToastTone::Success, "已将旁白结论正文插入原会话输入框");
            } else {
                let _ = show_aux_toast(ui, ToastTone::Info, "暂无可插入的旁白结论");
            }
            true
        }
        "open_scratchpad" => {
            let open_conflict = {
                let mut guard = ctrl.borrow_mut();
                let _ = guard.scratchpad.check_external_disk_change(now_epoch_ms());
                guard.bump_scratchpad();
                guard.scratchpad.has_any_conflict_open()
            };
            sync_conflict_overlay_flag(ui, open_conflict);
            open_aux_right_route(ui, emit, RightPanelRoute::Scratchpad);
            true
        }
        "save_composer_to_scratchpad" => {
            let (source_title, target) = {
                let model = ui.model.borrow();
                let title = model
                    .active_display_thread()
                    .map(|t| t.title.clone())
                    .filter(|t| !t.trim().is_empty());
                let target = BtwOwnerScope::from_store(&model).draft_target;
                (title, target)
            };
            let composer = ComposerContentSnapshot::capture_for_target(ui, &target);
            if !composer.has_savable_draft_content() {
                let _ = show_aux_toast(ui, ToastTone::Info, "主输入框为空，暂无可保存内容");
                return true;
            }
            let (outcome, conflict_open) = {
                let mut guard = ctrl.borrow_mut();
                let prev_active = guard.scratchpad.active_note_id.clone();
                let prev_dirty = guard.scratchpad.dirty;
                let prev_due = guard.scratchpad.next_flush_due_ms;
                let Some(saved_note) = guard.scratchpad.save_composer_snapshot(
                    &composer,
                    source_title,
                    now_epoch_ms(),
                ) else {
                    return true;
                };
                let out = guard.scratchpad.flush_now(now_epoch_ms());
                if matches!(out, ScratchpadFlushOutcome::Error(_)) {
                    // Roll back in-memory insertion on I/O error so composer + scratchpad stay atomic.
                    guard.scratchpad.notes.retain(|n| n.id != saved_note.id);
                    guard.scratchpad.active_note_id = prev_active
                        .filter(|id| guard.scratchpad.notes.iter().any(|n| n.id == *id))
                        .or_else(|| guard.scratchpad.notes.first().map(|n| n.id.clone()));
                    guard.scratchpad.dirty = prev_dirty;
                    guard.scratchpad.next_flush_due_ms = prev_due;
                }
                let open = guard.scratchpad.has_any_conflict_open();
                guard.bump_scratchpad();
                (out, open)
            };
            sync_conflict_overlay_flag(ui, conflict_open);
            match outcome {
                ScratchpadFlushOutcome::Saved { .. } => {
                    let empty_draft = workbench_core::store::GlobalScratchpadDraft {
                        id: String::new(),
                        content: String::new(),
                        images: Vec::new(),
                        files: Vec::new(),
                        source_thread_title: None,
                        created_at_ms: 0,
                        updated_at_ms: 0,
                    };
                    for intent in
                        build_replace_composer_intents(&target, &composer, &empty_draft, false)
                    {
                        emit(intent);
                    }
                    let _ = show_aux_toast(ui, ToastTone::Success, "已保存到全局草稿纸");
                }
                ScratchpadFlushOutcome::ExternalConflictDetected => {
                    let _ = show_aux_toast(
                        ui,
                        ToastTone::Warning,
                        "检测到草稿纸文件被外部修改，请先处理冲突后再保存（主输入框内容已保留）",
                    );
                }
                ScratchpadFlushOutcome::Error(err) => {
                    let _ = show_aux_toast(ui, ToastTone::Error, err);
                }
                ScratchpadFlushOutcome::NotDue => {}
            }
            true
        }
        "flush_scratchpad" => {
            let (outcome, conflict_open) = {
                let mut guard = ctrl.borrow_mut();
                let out = guard.scratchpad.flush_now(now_epoch_ms());
                let open = guard.scratchpad.has_any_conflict_open();
                guard.bump_scratchpad();
                (out, open)
            };
            sync_conflict_overlay_flag(ui, conflict_open);
            if let ScratchpadFlushOutcome::Error(err) = outcome {
                let _ = show_aux_toast(ui, ToastTone::Error, err);
            }
            true
        }
        "keep_local_scratchpad" => {
            let (had_conflict, res, open) = {
                let mut guard = ctrl.borrow_mut();
                let had = guard.scratchpad.external_conflict.is_some();
                let r = guard
                    .scratchpad
                    .resolve_external_conflict(ScratchpadExternalConflictAction::KeepLocal);
                guard.bump_scratchpad();
                (had, r, guard.scratchpad.has_any_conflict_open())
            };
            sync_conflict_overlay_flag(ui, open);
            if had_conflict {
                match res {
                    Ok(_) => {
                        let _ =
                            show_aux_toast(ui, ToastTone::Success, "已保留本地版本并覆盖磁盘草稿");
                    }
                    Err(e) => {
                        let _ = show_aux_toast(ui, ToastTone::Error, e);
                    }
                }
            }
            true
        }
        "reload_scratchpad_from_disk" => {
            let (had_conflict, open) = {
                let mut guard = ctrl.borrow_mut();
                let had = guard.scratchpad.external_conflict.is_some();
                let _ = guard
                    .scratchpad
                    .resolve_external_conflict(ScratchpadExternalConflictAction::ReloadFromDisk);
                guard.bump_scratchpad();
                (had, guard.scratchpad.has_any_conflict_open())
            };
            sync_conflict_overlay_flag(ui, open);
            if had_conflict {
                let _ = show_aux_toast(ui, ToastTone::Info, "已重新加载磁盘草稿内容");
            }
            true
        }
        _ => false,
    }
}

fn resolve_btw_action_owner_key(
    ui: &UiStore,
    payload: Option<&str>,
    ctrl: &Rc<RefCell<AuxController>>,
) -> String {
    if let Some(explicit) = payload.map(str::trim).filter(|s| !s.is_empty()) {
        return explicit.to_owned();
    }
    let scope = BtwOwnerScope::from_store(&ui.model.borrow());
    ctrl.borrow().btw.displayed_owner_key(&scope)
}

struct LiveAuxSlotPort;

impl AuxSlotPort for LiveAuxSlotPort {
    fn render_btw_panel(&self, cx: &FeatureCtx) -> AnyElement {
        let ctrl = controller_or_lazy_init(&cx.store);
        btw::render_btw_view(cx, ctrl)
    }

    fn render_scratchpad_panel(&self, cx: &FeatureCtx) -> AnyElement {
        let ctrl = controller_or_lazy_init(&cx.store);
        let rev = {
            let mut guard = ctrl.borrow_mut();
            let _ = guard.scratchpad.check_external_disk_change(now_epoch_ms());
            let open = guard.scratchpad.has_any_conflict_open();
            sync_conflict_overlay_flag(&cx.store, open);
            guard
                .scratchpad
                .dirty
                .then_some(guard.scratchpad.edit_revision)
        };
        if let Some(rev) = rev {
            schedule_debounced_scratchpad_flush(Rc::clone(&cx.store), Rc::clone(&ctrl), rev);
        }
        scratchpad::render_scratchpad_view(cx, ctrl)
    }
}

/// Returns WO-212's live [`AuxSlotPort`] implementation consumed by `211` (`features/workspace`).
pub fn aux_slot_port() -> Rc<dyn AuxSlotPort> {
    Rc::new(LiveAuxSlotPort)
}
