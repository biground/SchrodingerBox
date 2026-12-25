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

use crate::contracts::{
    AuxSlotPort, FeatureCtx, OverlayDismissTarget, PaletteCommandSpec, RightPanelRoute,
    SessionSubTab, UiIntent, UnfocusedSelectionAction,
};
use crate::store::UiStore;
use crate::theme::ToastTone;

use self::btw::{
    BtwManager, BtwOwnerScope, BtwReplyDisposition, BtwSelectionInput, show_aux_toast,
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
    pub local_rev: Signal<u64>,
}

impl AuxController {
    pub fn new(persistence: ScratchpadPersistence) -> Self {
        Self {
            btw: BtwManager::new(),
            scratchpad: ScratchpadManager::new(persistence),
            local_rev: signal(0),
        }
    }

    /// Bumps the domain-local reactive revision so only mounted auxiliary panels re-render.
    pub fn bump_local(&self) {
        let next = self.local_rev.get_untracked().saturating_add(1);
        self.local_rev.set(next);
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
    let ctrl = Rc::new(RefCell::new(AuxController::new(
        ScratchpadPersistence::from_runtime_defaults(),
    )));
    register_controller(ui, &ctrl);
    ctrl
}

/// One-time root installation hook for WO-212 using runtime persistence defaults.
pub fn install(cx: &FeatureCtx) {
    let _ = install_with_persistence(cx, ScratchpadPersistence::from_runtime_defaults());
}

/// Installs WO-212's observer, intent handler, and palette commands with an explicit
/// [`ScratchpadPersistence`] backend (used by both [`install`] and isolated unit tests).
pub fn install_with_persistence(
    cx: &FeatureCtx,
    persistence: ScratchpadPersistence,
) -> Rc<RefCell<AuxController>> {
    let ctrl = Rc::new(RefCell::new(AuxController::new(persistence)));
    register_controller(&cx.store, &ctrl);

    // Register read-only CoreEvent observer for `/btw` replies with strict
    // `(request_id, host_id, thread_id)` verification.
    let ctrl_obs = Rc::clone(&ctrl);
    cx.register_event_observer(AUX_DOMAIN_ID, move |_ui: &UiStore, event: &CoreEvent| {
        if matches!(
            event,
            CoreEvent::BtwExplainDelta { .. } | CoreEvent::BtwExplainFinished { .. }
        ) {
            let applied = {
                let mut guard = ctrl_obs.borrow_mut();
                matches!(
                    guard.btw.observe_core_event(event),
                    Some(BtwReplyDisposition::Applied { .. })
                )
            };
            if applied {
                ctrl_obs.borrow().bump_local();
            }
        }
    });

    // Register Stage 2 intent handler for `TriggerSelectionAction(SendToBtw)`,
    // `DismissOverlay(ScratchpadConflict)`, and `UiIntent::Custom { domain: "aux-212", .. }`.
    let ctrl_intent = Rc::clone(&ctrl);
    let emit = Rc::clone(&cx.emit);
    cx.register_intent_handler(AUX_DOMAIN_ID, move |ui: &UiStore, intent: &UiIntent| {
        handle_aux_intent(ui, intent, &ctrl_intent, &emit)
    });

    // Register command palette entries for `213`.
    cx.ports.palette_commands.register(PaletteCommandSpec {
        id: "aux.open_btw",
        title: "打开 /btw 旁白解释面板",
        subtitle: "独立只读旁白解释队列与会话（不污染主会话）",
        category: "辅助工具",
        shortcut_hint: Some("B"),
        keywords: &["btw", "explain", "旁白", "解释", "side"],
    });
    cx.ports.palette_commands.register(PaletteCommandSpec {
        id: "aux.open_scratchpad",
        title: "打开全局草稿纸",
        subtitle: "跨会话持久草稿纸与附件暂存",
        category: "辅助工具",
        shortcut_hint: None,
        keywords: &["scratchpad", "draft", "草稿纸", "便签"],
    });
    cx.ports.palette_commands.register(PaletteCommandSpec {
        id: "aux.save_composer_to_scratchpad",
        title: "保存当前输入框到全局草稿纸",
        subtitle: "将当前主输入框正文与附件转存到全局草稿纸并清空输入框",
        category: "辅助工具",
        shortcut_hint: None,
        keywords: &["scratchpad", "save", "draft", "保存草稿"],
    });

    ctrl
}

fn open_aux_right_route(ui: &UiStore, emit: &Rc<dyn Fn(UiIntent)>, route: RightPanelRoute) {
    emit(UiIntent::OpenRightRoute(route));
    let next_aux = ui.signals.aux_rev.get_untracked().saturating_add(1);
    ui.signals.aux_rev.set(next_aux);
}

fn handle_aux_intent(
    ui: &UiStore,
    intent: &UiIntent,
    ctrl: &Rc<RefCell<AuxController>>,
    emit: &Rc<dyn Fn(UiIntent)>,
) -> bool {
    match intent {
        UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::SendToBtw) => {
            let (scope, fallback_selection) = {
                let model = ui.model.borrow();
                let scope = BtwOwnerScope::from_store(&model);
                let fallback = extract_fallback_selection_from_active_thread(&model);
                (scope, fallback)
            };

            let pending_sel = ctrl.borrow_mut().btw.pending_selection.take();
            let chosen_selection = pending_sel.or(fallback_selection);

            let toast_msg = if let Some(sel) = chosen_selection {
                let (total, duplicate) = {
                    let mut guard = ctrl.borrow_mut();
                    let model = ui.model.borrow();
                    guard.btw.enqueue_selection(&scope, &model, sel)
                };
                if duplicate {
                    format!("该片段已在侧栏解释队列中（共 {total} 条）· 尚未发送")
                } else {
                    format!("已加入侧栏解释队列（共 {total} 条）· 尚未发送")
                }
            } else {
                let mut guard = ctrl.borrow_mut();
                let sess = guard.btw.ensure_session(&scope);
                sess.mode = btw::BtwPanelMode::Queue;
                "已打开 /btw 侧栏解释队列 · 可直接输入问题或划词收集".to_owned()
            };

            ui.overlays.borrow_mut().has_clearable_selection = false;
            open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
            show_aux_toast(ui, ToastTone::Info, toast_msg);
            ctrl.borrow().bump_local();
            true
        }
        UiIntent::DismissOverlay(OverlayDismissTarget::ScratchpadConflict) => {
            let open = {
                let mut guard = ctrl.borrow_mut();
                if guard.scratchpad.send_conflict.take().is_some() {
                    guard.bump_local();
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
            ctrl.borrow().bump_local();
            true
        }
        "enqueue_btw_selection" => {
            let Some(raw) = payload else {
                return false;
            };
            let Some(sel) = BtwSelectionInput::from_json_str(raw) else {
                return false;
            };
            let (total, duplicate) = {
                let mut guard = ctrl.borrow_mut();
                let model = ui.model.borrow();
                let scope = BtwOwnerScope::from_store(&model);
                guard.btw.enqueue_selection(&scope, &model, sel)
            };
            ui.overlays.borrow_mut().has_clearable_selection = false;
            open_aux_right_route(ui, emit, RightPanelRoute::Session(SessionSubTab::Btw));
            let msg = if duplicate {
                format!("该片段已在侧栏解释队列中（共 {total} 条）· 尚未发送")
            } else {
                format!("已加入侧栏解释队列（共 {total} 条）· 尚未发送")
            };
            show_aux_toast(ui, ToastTone::Info, msg);
            ctrl.borrow().bump_local();
            true
        }
        "cite_btw_conclusion" => {
            let owner_key = resolve_btw_action_owner_key(ui, payload, ctrl);
            let intent = ctrl
                .borrow_mut()
                .btw
                .build_cite_conclusion_intent(&owner_key);
            if let Some(intent) = intent {
                emit(intent);
                show_aux_toast(
                    ui,
                    ToastTone::Success,
                    "已将旁白结论作为引用加入原会话输入框",
                );
                true
            } else {
                show_aux_toast(ui, ToastTone::Info, "暂无可引用的旁白结论");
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
                show_aux_toast(ui, ToastTone::Success, "已将旁白结论正文插入原会话输入框");
            } else {
                show_aux_toast(ui, ToastTone::Info, "暂无可插入的旁白结论");
            }
            true
        }
        "open_scratchpad" => {
            let open_conflict = {
                let mut guard = ctrl.borrow_mut();
                let _ = guard.scratchpad.check_external_disk_change(now_epoch_ms());
                guard.bump_local();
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
                show_aux_toast(ui, ToastTone::Info, "主输入框为空，暂无可保存内容");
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
                guard.bump_local();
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
                    show_aux_toast(ui, ToastTone::Success, "已保存到全局草稿纸");
                }
                ScratchpadFlushOutcome::ExternalConflictDetected => {
                    show_aux_toast(
                        ui,
                        ToastTone::Warning,
                        "检测到草稿纸文件被外部修改，请先处理冲突后再保存（主输入框内容已保留）",
                    );
                }
                ScratchpadFlushOutcome::Error(err) => {
                    show_aux_toast(ui, ToastTone::Error, err);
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
                guard.bump_local();
                (out, open)
            };
            sync_conflict_overlay_flag(ui, conflict_open);
            if let ScratchpadFlushOutcome::Error(err) = outcome {
                show_aux_toast(ui, ToastTone::Error, err);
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
                guard.bump_local();
                (had, r, guard.scratchpad.has_any_conflict_open())
            };
            sync_conflict_overlay_flag(ui, open);
            if had_conflict {
                match res {
                    Ok(_) => show_aux_toast(ui, ToastTone::Success, "已保留本地版本并覆盖磁盘草稿"),
                    Err(e) => show_aux_toast(ui, ToastTone::Error, e),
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
                guard.bump_local();
                (had, guard.scratchpad.has_any_conflict_open())
            };
            sync_conflict_overlay_flag(ui, open);
            if had_conflict {
                show_aux_toast(ui, ToastTone::Info, "已重新加载磁盘草稿内容");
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

fn extract_fallback_selection_from_active_thread(
    model: &workbench_core::model::WorkbenchStore,
) -> Option<BtwSelectionInput> {
    let thread = model.active_display_thread()?;
    for item in thread.transcript.iter().rev() {
        match item {
            workbench_core::model::TranscriptItem::AssistantMessage { id, content, .. }
            | workbench_core::model::TranscriptItem::UserMessage { id, content, .. }
                if !content.trim().is_empty() =>
            {
                let trimmed = content.trim();
                let snippet = btw::truncate_utf8_ellipsis(trimmed, 240);
                return Some(BtwSelectionInput {
                    target_item_id: id.clone(),
                    source_start: 0,
                    source_end: snippet.len(),
                    quote: snippet,
                    source_label: None,
                    extra_ranges: Vec::new(),
                });
            }
            _ => {}
        }
    }
    None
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
