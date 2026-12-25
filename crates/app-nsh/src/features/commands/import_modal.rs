//! Centered modal overlay for read-only discovery and idempotent batch import of local
//! external Harness sessions (Codex, Antigravity `agy`, and Pi) (`WO-213`).
//!
//! 1:1 migration of `crates/app/src/layout/import_sessions.rs` into the NSH reactive shell:
//! - Source Harness filter tabs (`全部`, `Codex`, `agy`, `Pi`) with live filtered counts
//! - Current-workspace filter with platform-aware Windows/Unix path normalization
//! - Real-time search across title, workspace path, external session ID, and engine label
//! - Multi-select & Select-All/Deselect-All limited strictly to importable unimported sessions
//! - Duplicate-import guard (`(HarnessKind, external_session_id)` deduplication & active-import lock)
//! - Skipped corrupt/empty files diagnostic notice & import outcome receipt
//! - Sibling scrim backdrop + centered foreground card with `>= 15px` UI font floor
//!   (`>= 13px` for monospace workspace path / scan directory code snippets).

use std::collections::BTreeSet;
use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::keymap::When;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    DiscoveredLocalSession, HarnessKind, LocalSessionImportItem, LocalSessionImportOutcome,
    LocalSessionScanSummary, WorkbenchStore, normalize_local_workspace_path, split_search_terms,
};

use crate::contracts::{FeatureCtx, OverlayDismissTarget, UiIntent};
use crate::store::ImportDispatchOutcome;
use crate::theme::{NshTheme, ToastTone, current_theme};

use super::{
    CommandsFeatureState, code_font_px, show_local_toast, sync_overlay_composing_flag, ui_font_px,
    ui_primary_font_px,
};

/// Complete target identity snapshot captured when submitting an import batch (`P2-04`, `N09`).
///
/// Accurately distinguishes blank local new-thread drafts, remote new-thread drafts
/// (`remote_new_thread_draft`), specific local threads, and remote threads across hosts/shared
/// workspaces so late outcomes never hijack a switched target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOriginTarget {
    pub is_remote: bool,
    pub is_remote_new_draft: bool,
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub local_thread_id: Option<String>,
    pub batch_seq: u64,
}

impl ImportOriginTarget {
    /// Captures the exact active display target from `model` for batch `batch_seq`.
    pub fn capture(model: &WorkbenchStore, batch_seq: u64) -> Self {
        if let Some(remote) = model.active_remote_thread.as_ref() {
            Self {
                is_remote: true,
                is_remote_new_draft: false,
                host_id: Some(remote.host_id.clone()),
                shared_workspace_id: Some(remote.shared_workspace_id.clone()),
                local_thread_id: Some(remote.summary.thread_id.clone()),
                batch_seq,
            }
        } else if let Some(draft) = model.remote_new_thread_draft.as_ref() {
            Self {
                is_remote: true,
                is_remote_new_draft: true,
                host_id: Some(draft.host_id.clone()),
                shared_workspace_id: Some(draft.shared_workspace_id.clone()),
                local_thread_id: None,
                batch_seq,
            }
        } else {
            Self {
                is_remote: false,
                is_remote_new_draft: false,
                host_id: None,
                shared_workspace_id: None,
                local_thread_id: model.active_thread_id.clone(),
                batch_seq,
            }
        }
    }

    /// Returns `true` strictly when the active display target in `model` still equals `self`.
    pub fn matches_current(&self, model: &WorkbenchStore) -> bool {
        Self::capture(model, self.batch_seq) == *self
    }
}

/// View-model state for the "扫描并导入本地会话" modal (`WO-213`).
#[derive(Debug, Clone, Default)]
pub struct ImportSessionsModalState {
    pub open: bool,
    pub scanning: bool,
    pub importing: bool,
    pub is_composing: bool,
    pub sessions: Vec<DiscoveredLocalSession>,
    pub skipped_count: usize,
    pub skipped_samples: Vec<String>,
    pub selected_keys: BTreeSet<(HarnessKind, String)>,
    pub engine_filter: Option<HarnessKind>,
    pub query: String,
    pub only_current_workspace: bool,
    pub current_workspace_path: Option<String>,
    pub error_message: Option<String>,
    pub last_import_summary: Option<String>,
    /// Legacy local active-thread mirror kept in sync with [`Self::import_origin_target`].
    pub import_origin_thread_id: Option<String>,
    /// Full local/remote/blank target identity + batch sequence captured at submit (`P2-04`).
    pub import_origin_target: Option<ImportOriginTarget>,
    /// Authoritative dispatch sequence of the currently locked import batch (`G05`).
    pub active_import_batch_seq: Option<u64>,
    /// Last terminal import failure sequence already consumed by this modal (`P1-13`).
    pub last_consumed_terminal_failure_seq: u64,
    /// Last uncertain-outcome import sequence already consumed by this modal (`B05`).
    pub last_consumed_uncertain_outcome_seq: u64,
}

/// Normalizes a workspace path for equality comparison with platform semantics.
pub fn normalize_workspace_path_for_match(raw: &str, windows_semantics: bool) -> String {
    let normalized = normalize_local_workspace_path(raw);
    if !windows_semantics || normalized.is_empty() {
        return normalized;
    }
    let unified = normalized.replace('/', "\\");
    let trimmed = unified.trim_end_matches('\\');
    if trimmed.is_empty() {
        return "\\".to_string();
    }
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

/// Compares `session_path` against `target_workspace` under explicit Windows/Unix semantics.
pub fn workspace_paths_match_with_platform(
    session_path: &str,
    target_workspace: &str,
    windows_semantics: bool,
) -> bool {
    let a = normalize_workspace_path_for_match(session_path, windows_semantics);
    let b = normalize_workspace_path_for_match(target_workspace, windows_semantics);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if windows_semantics {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

/// Compares two local workspace paths using the active build platform's path semantics.
pub fn workspace_paths_match(session_path: &str, target_workspace: &str) -> bool {
    workspace_paths_match_with_platform(session_path, target_workspace, cfg!(windows))
}

/// Formats the 1:1 receipt toast `(tone, message)` for [`LocalSessionImportOutcome`]
/// matching `crates/app/src/layout/events.rs:2194-2233` (`P1-3` / `P2-7`).
pub fn format_import_outcome_toast_with_tone(
    outcome: &LocalSessionImportOutcome,
) -> (ToastTone, String) {
    if outcome.imported_count > 0 && outcome.failed_count == 0 {
        if outcome.skipped_duplicate_count > 0 {
            (
                ToastTone::Success,
                format!(
                    "已导入 {} 个本地会话，跳过 {} 个已存在会话",
                    outcome.imported_count, outcome.skipped_duplicate_count
                ),
            )
        } else {
            (
                ToastTone::Success,
                format!("已成功导入 {} 个本地会话", outcome.imported_count),
            )
        }
    } else if outcome.imported_count > 0 {
        (
            ToastTone::Info,
            format!(
                "已导入 {} 个会话，{} 个失败，{} 个已存在跳过",
                outcome.imported_count, outcome.failed_count, outcome.skipped_duplicate_count
            ),
        )
    } else if outcome.failed_count > 0 {
        (
            ToastTone::Error,
            format!("导入失败（{} 个会话未能导入）", outcome.failed_count),
        )
    } else if outcome.skipped_duplicate_count > 0 {
        (
            ToastTone::Info,
            format!(
                "所选 {} 个会话均已导入，未重复创建",
                outcome.skipped_duplicate_count
            ),
        )
    } else {
        (ToastTone::Info, "未导入新的本地会话".to_owned())
    }
}

/// Formats a concise user-visible receipt toast for [`LocalSessionImportOutcome`].
pub fn format_import_outcome_toast(outcome: &LocalSessionImportOutcome) -> String {
    format_import_outcome_toast_with_tone(outcome).1
}

impl ImportSessionsModalState {
    /// Initializes modal state when opening the import overlay.
    pub fn on_opened(
        &mut self,
        current_workspace_path: Option<String>,
        only_current_workspace: bool,
        start_scanning: bool,
    ) {
        self.open = true;
        self.scanning = start_scanning;
        self.importing = false;
        self.is_composing = false;
        self.error_message = None;
        self.last_import_summary = None;
        self.import_origin_thread_id = None;
        self.import_origin_target = None;
        self.active_import_batch_seq = None;
        self.selected_keys.clear();
        self.engine_filter = None;
        self.query.clear();
        self.current_workspace_path = current_workspace_path;
        self.only_current_workspace =
            only_current_workspace && self.current_workspace_path.is_some();
    }

    /// Resets transient modal flags and clears any pending import origin upon close (`P2-04`).
    pub fn on_closed(&mut self) {
        self.open = false;
        self.scanning = false;
        self.importing = false;
        self.is_composing = false;
        self.import_origin_thread_id = None;
        self.import_origin_target = None;
        self.active_import_batch_seq = None;
    }

    /// Clears import lock and origin snapshot upon terminal failure (disconnect / cancel / error).
    pub fn fail_import_batch(&mut self, reason: String) {
        self.importing = false;
        self.import_origin_thread_id = None;
        self.import_origin_target = None;
        self.active_import_batch_seq = None;
        self.error_message = Some(reason);
    }

    /// Reconciles `already_imported` flags on discovered candidates against the authoritative
    /// `model.threads` list (used on `OutcomeUncertain` unlock after `Lagged` / channel close, `B05`).
    pub fn sync_already_imported_from_model(&mut self, model: &WorkbenchStore) {
        for thread in &model.threads {
            let Some(native_sid) = thread.native_session_id.as_deref() else {
                continue;
            };
            for session in &mut self.sessions {
                if session.harness == thread.harness && session.external_session_id == native_sid {
                    session.already_imported = true;
                    session.existing_thread_id = Some(thread.id.clone());
                    session.existing_thread_archived = false;
                    session.unimportable_reason = None;
                }
            }
            self.selected_keys
                .remove(&(thread.harness, native_sid.to_string()));
        }
    }

    /// Applies a read-only scan summary while preserving selections only for still-importable items.
    pub fn apply_scan_summary(&mut self, summary: LocalSessionScanSummary) {
        self.scanning = false;
        self.error_message = None;
        self.sessions = summary.sessions;
        self.skipped_count = summary.skipped_count;
        self.skipped_samples = summary.skipped_samples;
        let valid_importable: BTreeSet<(HarnessKind, String)> = self
            .sessions
            .iter()
            .filter(|s| s.is_importable())
            .map(DiscoveredLocalSession::dedupe_key)
            .collect();
        self.selected_keys.retain(|k| valid_importable.contains(k));
    }

    /// Applies an authoritative import batch outcome, marking newly imported sessions
    /// `already_imported = true`, clearing their selection keys, and surfacing errors/receipts.
    pub fn apply_import_outcome(&mut self, outcome: &LocalSessionImportOutcome) {
        self.importing = false;
        self.active_import_batch_seq = None;
        self.apply_late_import_outcome_non_settling(outcome);
    }

    /// Updates `already_imported` flags, selections, and receipt summary from a late/background
    /// import outcome WITHOUT modifying `self.importing` or `self.import_origin_target` (`E07`).
    pub fn apply_late_import_outcome_non_settling(&mut self, outcome: &LocalSessionImportOutcome) {
        for thread in &outcome.imported_threads {
            let Some(native_sid) = thread.native_session_id.as_deref() else {
                continue;
            };
            for session in &mut self.sessions {
                if session.harness == thread.harness && session.external_session_id == native_sid {
                    session.already_imported = true;
                    session.existing_thread_id = Some(thread.id.clone());
                    session.existing_thread_archived = false;
                    session.unimportable_reason = None;
                }
            }
            self.selected_keys
                .remove(&(thread.harness, native_sid.to_string()));
        }
        self.last_import_summary = Some(format_import_outcome_toast(outcome));
        if !outcome.errors.is_empty() {
            self.error_message = Some(outcome.errors.join("；"));
        } else if !self.importing {
            self.error_message = None;
        }
    }

    fn matches_non_engine_filters(&self, session: &DiscoveredLocalSession) -> bool {
        if self.only_current_workspace
            && let Some(ref target_ws) = self.current_workspace_path
            && !workspace_paths_match(&session.workspace_path, target_ws)
        {
            return false;
        }
        let trimmed = self.query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let terms = split_search_terms(trimmed);
        let title_l = session.title.to_lowercase();
        let ws_l = session.workspace_path.to_lowercase();
        let id_l = session.external_session_id.to_lowercase();
        let engine_l = session.harness.label().to_lowercase();
        terms.iter().all(|term| {
            let t = term.to_lowercase();
            title_l.contains(&t) || ws_l.contains(&t) || id_l.contains(&t) || engine_l.contains(&t)
        })
    }

    /// Indices into `self.sessions` passing engine, workspace, and keyword filters.
    pub fn filtered_indices(&self) -> Vec<usize> {
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                if let Some(engine) = self.engine_filter
                    && s.harness != engine
                {
                    return false;
                }
                self.matches_non_engine_filters(s)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Count of sessions matching non-engine filters for the given engine tab (`None` = All).
    pub fn count_for_engine(&self, engine: Option<HarnessKind>) -> usize {
        self.sessions
            .iter()
            .filter(|s| {
                if let Some(target) = engine
                    && s.harness != target
                {
                    return false;
                }
                self.matches_non_engine_filters(s)
            })
            .count()
    }

    /// Dedupe keys of all currently filtered sessions that are still importable.
    pub fn unimported_filtered_keys(&self) -> Vec<(HarnessKind, String)> {
        self.filtered_indices()
            .into_iter()
            .filter_map(|idx| {
                let s = self.sessions.get(idx)?;
                s.is_importable().then(|| s.dedupe_key())
            })
            .collect()
    }

    /// Returns `true` when at least one filtered unimported item exists and all are selected.
    pub fn all_filtered_unimported_selected(&self) -> bool {
        let keys = self.unimported_filtered_keys();
        !keys.is_empty() && keys.iter().all(|k| self.selected_keys.contains(k))
    }

    /// Toggles selection of every currently filtered importable unimported session.
    pub fn toggle_select_all_unimported(&mut self) {
        let keys = self.unimported_filtered_keys();
        if keys.is_empty() {
            return;
        }
        if keys.iter().all(|k| self.selected_keys.contains(k)) {
            for k in keys {
                self.selected_keys.remove(&k);
            }
        } else {
            for k in keys {
                self.selected_keys.insert(k);
            }
        }
    }

    /// Toggles selection for a single importable session (ignores already-imported or unimportable).
    pub fn toggle_selection(&mut self, harness: HarnessKind, external_session_id: &str) {
        let is_importable = self.sessions.iter().any(|s| {
            s.harness == harness
                && s.external_session_id == external_session_id
                && s.is_importable()
        });
        if !is_importable {
            return;
        }
        let key = (harness, external_session_id.to_string());
        if !self.selected_keys.remove(&key) {
            self.selected_keys.insert(key);
        }
    }

    /// Collects deduplicated [`LocalSessionImportItem`] descriptors for selected importable sessions.
    pub fn selected_import_items(&self) -> Vec<LocalSessionImportItem> {
        let mut seen = BTreeSet::new();
        let mut items = Vec::new();
        for s in &self.sessions {
            let key = s.dedupe_key();
            if s.is_importable() && self.selected_keys.contains(&key) && seen.insert(key) {
                items.push(s.to_import_item());
            }
        }
        items
    }
}

/// Triggers a fresh read-only local session scan (no-op while scanning or importing, and blocked
/// whenever the event channel has closed or command transport is disconnected, `F11`).
pub fn rescan_local_sessions(cx: &FeatureCtx, state: &CommandsFeatureState) {
    let can_scan = !*cx.store.event_channel_closed.borrow()
        && !*cx.store.transport_disconnected.borrow()
        && cx.store.has_live_transport();
    {
        let mut imp = state.import_sessions.borrow_mut();
        if imp.scanning || imp.importing {
            return;
        }
        if !can_scan {
            imp.scanning = false;
            imp.error_message = Some("事件通道已关闭或核心已断开，无法扫描本地会话".to_owned());
            drop(imp);
            state.bump_ui();
            return;
        }
        imp.error_message = None;
        if cx.store.core.is_some() {
            imp.scanning = true;
        }
    }
    state.bump_ui();
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::ScanLocalSessions { roots: None },
    )));
}

/// Submits the deduplicated batch of selected importable sessions to `CoreRuntime`.
///
/// Inspects the authoritative parent-layer [`crate::store::ImportDispatchReceipt`] immediately
/// after dispatch (`P1-13`): never latches `importing = true` on `Disconnected` / `Rejected`.
pub fn submit_import_selected_sessions(cx: &FeatureCtx, state: &CommandsFeatureState) {
    let items = {
        let imp = state.import_sessions.borrow();
        if imp.importing || imp.scanning {
            return;
        }
        imp.selected_import_items()
    };
    if items.is_empty() {
        show_local_toast(&cx.store, ToastTone::Info, "请先勾选至少一个可导入会话");
        return;
    }

    let prev_seq = cx.store.transient.borrow().import_dispatch_seq;
    let (origin_tid, origin_target) = {
        let model = cx.store.model.borrow();
        let tid = if model.active_remote_thread.is_some() {
            None
        } else {
            model.active_thread_id.clone()
        };
        let target = ImportOriginTarget::capture(&model, prev_seq.saturating_add(1));
        (tid, target)
    };

    {
        let mut imp = state.import_sessions.borrow_mut();
        imp.error_message = None;
        imp.last_import_summary = None;
    }

    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::ImportLocalSessions { items, roots: None },
    )));

    let receipt = {
        let tr = cx.store.transient.borrow();
        if tr.import_dispatch_seq > prev_seq {
            tr.last_import_dispatch_receipt.clone()
        } else {
            None
        }
    };

    match receipt {
        Some(r) => match r.outcome {
            ImportDispatchOutcome::Accepted | ImportDispatchOutcome::QueuedBackpressure => {
                let mut imp = state.import_sessions.borrow_mut();
                imp.importing = true;
                imp.active_import_batch_seq = Some(r.seq);
                imp.import_origin_thread_id = origin_tid;
                imp.import_origin_target = Some(ImportOriginTarget {
                    batch_seq: r.seq,
                    ..origin_target
                });
            }
            ImportDispatchOutcome::Disconnected => {
                let msg = "后台核心通道已断开，未能提交导入请求，请重连后重试".to_owned();
                {
                    let mut imp = state.import_sessions.borrow_mut();
                    imp.last_consumed_terminal_failure_seq =
                        imp.last_consumed_terminal_failure_seq.max(r.seq);
                    imp.fail_import_batch(msg.clone());
                }
                show_local_toast(&cx.store, ToastTone::Error, msg);
            }
            ImportDispatchOutcome::Rejected(reason) => {
                {
                    let mut imp = state.import_sessions.borrow_mut();
                    imp.last_consumed_terminal_failure_seq =
                        imp.last_consumed_terminal_failure_seq.max(r.seq);
                    imp.fail_import_batch(reason.clone());
                }
                show_local_toast(&cx.store, ToastTone::Error, reason);
            }
        },
        None => {
            // Mock `cx.emit` path without `bridge::dispatch`: keep historical fallback behavior.
            let mut imp = state.import_sessions.borrow_mut();
            let fallback_seq = origin_target.batch_seq;
            imp.import_origin_thread_id = origin_tid;
            imp.import_origin_target = Some(origin_target);
            if cx.store.core.is_some() {
                imp.importing = true;
                imp.active_import_batch_seq = Some(fallback_seq);
            }
        }
    }
    state.bump_ui();
}

/// Atomically withdraws the currently queued (unaccepted) import batch from `pending_backpressure`
/// and immediately unlocks the import modal (`B04`).
pub fn withdraw_queued_import_from_modal(cx: &FeatureCtx, state: &CommandsFeatureState) -> bool {
    let batch_seq = {
        let imp = state.import_sessions.borrow();
        if !imp.importing {
            return false;
        }
        imp.active_import_batch_seq
            .or_else(|| imp.import_origin_target.as_ref().map(|o| o.batch_seq))
            .or_else(|| {
                cx.store
                    .transient
                    .borrow()
                    .pending_import_batches
                    .back()
                    .copied()
            })
    };
    let Some(seq) = batch_seq else {
        return false;
    };
    if !crate::bridge::dispatch::withdraw_queued_import_batch(&cx.store, seq) {
        return false;
    }
    let _ = super::consume_import_terminal_failure(&cx.store, state);
    if state.import_sessions.borrow().importing {
        let mut imp = state.import_sessions.borrow_mut();
        imp.last_consumed_terminal_failure_seq = imp.last_consumed_terminal_failure_seq.max(seq);
        imp.fail_import_batch("已撤回排队等待中的导入请求".to_owned());
        drop(imp);
        state.bump_ui();
    }
    true
}

/// Opens an already-imported local thread from the import modal, guarding archived sessions.
pub fn open_imported_thread_from_modal(
    cx: &FeatureCtx,
    state: &CommandsFeatureState,
    thread_id: String,
    archived_hint: bool,
) {
    if state.import_sessions.borrow().importing {
        return;
    }
    let is_archived = archived_hint || cx.store.model.borrow().is_thread_archived(&thread_id);
    if is_archived {
        show_local_toast(
            &cx.store,
            ToastTone::Info,
            "该会话已归档，可在「设置 → 归档会话」中查看或恢复",
        );
        return;
    }
    let present_locally = cx
        .store
        .model
        .borrow()
        .threads
        .iter()
        .any(|t| t.id == thread_id);
    if !present_locally && cx.store.core.is_none() {
        show_local_toast(&cx.store, ToastTone::Info, "未在当前会话列表中找到该条目");
        return;
    }
    cx.dispatch(UiIntent::CloseImportModal);
    cx.dispatch(UiIntent::SelectThread {
        host_id: None,
        shared_workspace_id: None,
        thread_id,
        target_seq: None,
    });
}

fn render_harness_badge(theme: &NshTheme, harness: HarnessKind) -> AnyElement {
    let (accent, label) = match harness {
        HarnessKind::Codex => (theme.signal_running_ink, "Codex"),
        HarnessKind::Agy => (theme.aside_accent(), "agy"),
        HarnessKind::Pi => (theme.good_ink, "Pi"),
    };
    view()
        .px(px(8.))
        .py(px(2.))
        .rounded(theme.r_chip)
        .bg(accent.opacity(0.14))
        .border_1()
        .border_color(accent.opacity(0.42))
        .flex_shrink_0()
        .child(
            text(label)
                .text_size(ui_font_px(theme))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent),
        )
        .into_element()
}

fn import_modal_width(vw: f32) -> f32 {
    (vw.max(640.0) - 48.0).clamp(500.0, 820.0)
}

fn import_modal_max_height(vh: f32) -> f32 {
    (vh.max(480.0) - 72.0).clamp(380.0, 660.0)
}

fn import_list_max_height(vh: f32) -> f32 {
    (import_modal_max_height(vh) - 230.0).max(180.0)
}

/// Handles `Esc` while the import modal is open (`P1-1` / `P2-2`):
/// ignores IME composition and active import batches, otherwise dispatches
/// `UiIntent::DismissOverlay(OverlayDismissTarget::ImportSessionsModal)`.
pub fn handle_import_modal_escape(cx: &FeatureCtx, state: &CommandsFeatureState) -> bool {
    {
        let imp = state.import_sessions.borrow();
        if !imp.open || imp.is_composing || imp.importing {
            return false;
        }
    }
    cx.dispatch(UiIntent::DismissOverlay(
        OverlayDismissTarget::ImportSessionsModal,
    ));
    true
}

/// Renders the centered local-session discovery & batch import modal using sibling scrim backdrop +
/// centered foreground card (`WO-213`).
pub fn render_import_sessions_overlay(
    cx: FeatureCtx,
    state: Rc<CommandsFeatureState>,
) -> AnyElement {
    let theme = current_theme();
    let import_query_sig = state.import_query_sig;

    // Modal-scoped `When::Always` Escape binding so first-press Esc dismisses even while the
    // native search input is focused (disposed automatically when modal unmounts, `P1-1`).
    if try_os().is_some() {
        let cx_esc = cx.clone();
        let state_esc = Rc::clone(&state);
        on_key_with(
            "escape",
            KeyOptions {
                scope: KeyScope::Window,
                when: When::Always,
                repeat: false,
                ..Default::default()
            },
            move |_| {
                let _ = handle_import_modal_escape(&cx_esc, &state_esc);
            },
        );
    }

    let cx_backdrop = cx.clone();
    let state_backdrop = Rc::clone(&state);

    let cx_comp = cx.clone();
    let state_comp = Rc::clone(&state);

    let cx_keypress = cx.clone();
    let state_keypress = Rc::clone(&state);

    let state_change = Rc::clone(&state);

    let store_w = Rc::clone(&cx.store);
    let store_max_h = Rc::clone(&cx.store);

    let header_host = {
        let cx_hdr = cx.clone();
        let state_hdr = Rc::clone(&state);
        dynamic(move || {
            let _ = state_hdr.ui_rev.get();
            let theme = current_theme();
            let (scanning, importing, total_count, importable_total) = {
                let imp = state_hdr.import_sessions.borrow();
                (
                    imp.scanning,
                    imp.importing,
                    imp.sessions.len(),
                    imp.sessions.iter().filter(|s| s.is_importable()).count(),
                )
            };
            let cx_rescan = cx_hdr.clone();
            let state_rescan = Rc::clone(&state_hdr);
            let cx_close = cx_hdr.clone();
            let hover_bg = theme.hover;

            view()
                .test_id("import-sessions-header")
                .px(px(16.))
                .py(px(12.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .min_w(px(0.))
                        .child(
                            text("⇣")
                                .text_size(ui_primary_font_px(&theme))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.brand)
                                .flex_shrink_0(),
                        )
                        .child(
                            text("扫描并导入本地会话")
                                .text_size(ui_primary_font_px(&theme))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .test_id("import-sessions-summary-pill")
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(theme.r_chip)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .child(
                                    text(SharedString::from(if scanning {
                                        "正在只读扫描…".to_owned()
                                    } else {
                                        format!(
                                            "共 {total_count} 个 · 可导入 {importable_total} 个"
                                        )
                                    }))
                                    .text_size(ui_font_px(&theme))
                                    .text_color(theme.text_muted),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(
                            view()
                                .test_id("btn-import-sessions-rescan")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .when(!(scanning || importing), |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                        move || {
                                            rescan_local_sessions(&cx_rescan, &state_rescan);
                                        },
                                    )
                                })
                                .child(text("重新扫描").text_size(ui_font_px(&theme)).text_color(
                                    if scanning || importing {
                                        theme.text_faint
                                    } else {
                                        theme.text
                                    },
                                )),
                        )
                        .child(
                            view()
                                .test_id("btn-import-sessions-close")
                                .size(px(32.))
                                .rounded(theme.r_control)
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!importing, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                        move || {
                                            cx_close.dispatch(UiIntent::CloseImportModal);
                                        },
                                    )
                                })
                                .child(text("×").text_size(ui_primary_font_px(&theme)).text_color(
                                    if importing {
                                        theme.text_faint
                                    } else {
                                        theme.text_muted
                                    },
                                )),
                        ),
                )
                .into_element()
        })
    };

    let filter_chips_host = {
        let state_f = Rc::clone(&state);
        dynamic(move || {
            let _ = state_f.ui_rev.get();
            let theme = current_theme();
            let imp = state_f.import_sessions.borrow();
            let engine_filter = imp.engine_filter;
            let only_current_ws = imp.only_current_workspace;
            let has_current_ws = imp.current_workspace_path.is_some();
            let hover_bg = theme.hover;

            let engine_tabs: [(Option<HarnessKind>, &'static str, &'static str); 4] = [
                (None, "全部", "btn-import-filter-all"),
                (Some(HarnessKind::Codex), "Codex", "btn-import-filter-codex"),
                (Some(HarnessKind::Agy), "agy", "btn-import-filter-agy"),
                (Some(HarnessKind::Pi), "Pi", "btn-import-filter-pi"),
            ];

            let mut tabs_row = view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .flex_wrap();

            for (eng, label, tab_id) in engine_tabs {
                let active = engine_filter == eng;
                let cnt = imp.count_for_engine(eng);
                let state_tab = Rc::clone(&state_f);
                tabs_row = tabs_row.child(
                    view()
                        .test_id(tab_id)
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_chip)
                        .bg(if active {
                            theme.accent_soft
                        } else {
                            theme.inset
                        })
                        .border_1()
                        .border_color(if active { theme.brand } else { theme.line })
                        .cursor_pointer()
                        .when(!active, |el| el.hover(move |s| s.bg(hover_bg)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .on_press(move || {
                            state_tab.import_sessions.borrow_mut().engine_filter = eng;
                            state_tab.bump_ui();
                        })
                        .child(
                            text(label)
                                .text_size(ui_font_px(&theme))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active {
                                    theme.brand
                                } else {
                                    theme.text_muted
                                }),
                        )
                        .child(
                            text(SharedString::from(cnt.to_string()))
                                .text_size(ui_font_px(&theme))
                                .text_color(if active {
                                    theme.brand
                                } else {
                                    theme.text_faint
                                }),
                        ),
                );
            }

            let state_ws = Rc::clone(&state_f);
            let ws_toggle = view()
                .test_id("btn-import-filter-current-ws")
                .h(px(32.))
                .px(px(10.))
                .rounded(theme.r_chip)
                .bg(if only_current_ws {
                    theme.accent_soft
                } else {
                    theme.inset
                })
                .border_1()
                .border_color(if only_current_ws {
                    theme.brand
                } else {
                    theme.line
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .when(has_current_ws, |el| {
                    el.cursor_pointer().on_press(move || {
                        let mut imp = state_ws.import_sessions.borrow_mut();
                        imp.only_current_workspace = !imp.only_current_workspace;
                        drop(imp);
                        state_ws.bump_ui();
                    })
                })
                .child(
                    text(if only_current_ws { "☑" } else { "☐" })
                        .text_size(ui_font_px(&theme))
                        .text_color(if !has_current_ws {
                            theme.text_faint
                        } else if only_current_ws {
                            theme.brand
                        } else {
                            theme.text_muted
                        }),
                )
                .child(
                    text("仅当前工作区")
                        .text_size(ui_font_px(&theme))
                        .text_color(if !has_current_ws {
                            theme.text_faint
                        } else if only_current_ws {
                            theme.brand
                        } else {
                            theme.text_muted
                        }),
                );

            let current_ws_path = imp.current_workspace_path.clone();
            let top_bar = view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .flex_wrap()
                .child(tabs_row)
                .child(ws_toggle);

            if only_current_ws && let Some(ws_path) = current_ws_path {
                view()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(top_bar)
                    .child(
                        view()
                            .test_id("import-current-workspace-filter-row")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .min_w(px(0.))
                            .child(
                                text("当前工作区过滤：")
                                    .flex_shrink_0()
                                    .text_size(ui_font_px(&theme))
                                    .text_color(theme.text_muted),
                            )
                            .child(
                                text(SharedString::from(ws_path))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(code_font_px(&theme))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .into_element()
            } else {
                top_bar.into_element()
            }
        })
    };

    let select_all_host = {
        let state_sel = Rc::clone(&state);
        dynamic(move || {
            let _ = state_sel.ui_rev.get();
            let theme = current_theme();
            let (filtered_importable_count, all_selected, importing) = {
                let imp = state_sel.import_sessions.borrow();
                (
                    imp.unimported_filtered_keys().len(),
                    imp.all_filtered_unimported_selected(),
                    imp.importing,
                )
            };
            let state_toggle = Rc::clone(&state_sel);
            let hover_bg = theme.hover;
            let enabled = filtered_importable_count > 0 && !importing;

            view()
                .test_id("btn-import-toggle-select-all")
                .h(px(36.))
                .px(px(12.))
                .rounded(theme.r_control)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .flex_shrink_0()
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            state_toggle
                                .import_sessions
                                .borrow_mut()
                                .toggle_select_all_unimported();
                            state_toggle.bump_ui();
                        })
                })
                .child(
                    text(if all_selected { "☑" } else { "☐" })
                        .text_size(ui_font_px(&theme))
                        .text_color(if !enabled {
                            theme.text_faint
                        } else if all_selected {
                            theme.brand
                        } else {
                            theme.text_muted
                        }),
                )
                .child(
                    text(SharedString::from(if all_selected {
                        format!("取消全选 ({filtered_importable_count})")
                    } else {
                        format!("全选未导入 ({filtered_importable_count})")
                    }))
                    .text_size(ui_font_px(&theme))
                    .text_color(if enabled {
                        theme.text
                    } else {
                        theme.text_faint
                    }),
                )
                .into_element()
        })
    };

    let body_host = {
        let cx_body = cx.clone();
        let state_body = Rc::clone(&state);
        dynamic(move || {
            let _ = state_body.ui_rev.get();
            let theme = current_theme();
            render_import_body(&cx_body, &state_body, &theme)
        })
    };

    let footer_host = {
        let cx_ft = cx.clone();
        let state_ft = Rc::clone(&state);
        dynamic(move || {
            let _ = state_ft.ui_rev.get();
            let theme = current_theme();
            let (selected_count, importing, scanning, error_message, last_import_summary) = {
                let imp = state_ft.import_sessions.borrow();
                (
                    imp.selected_keys.len(),
                    imp.importing,
                    imp.scanning,
                    imp.error_message.clone(),
                    imp.last_import_summary.clone(),
                )
            };
            let cx_cancel = cx_ft.clone();
            let cx_confirm = cx_ft.clone();
            let state_confirm = Rc::clone(&state_ft);
            let hover_bg = theme.hover;
            let can_import = selected_count > 0 && !importing && !scanning;

            let status_text = error_message.clone().unwrap_or_else(|| {
                if importing {
                    "正在将选中会话与历史消息写入本地 SQLite…".to_owned()
                } else if let Some(summary) = last_import_summary {
                    summary
                } else if selected_count > 0 {
                    format!(
                        "已选择 {selected_count} 个可导入会话，导入后将保留原生会话 ID 支持直接续聊"
                    )
                } else {
                    "导入按「引擎 + 原生会话 ID」幂等防重，绝不修改外部源文件".to_owned()
                }
            });

            view()
                .test_id("import-sessions-footer")
                .px(px(16.))
                .py(px(12.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    text(SharedString::from(status_text))
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(ui_font_px(&theme))
                        .text_color(if error_message.is_some() {
                            theme.bad_ink
                        } else {
                            theme.text_muted
                        }),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(
                            view()
                                .test_id("btn-import-sessions-cancel")
                                .h(px(34.))
                                .px(px(14.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .items_center()
                                .when(!importing, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                        move || {
                                            cx_cancel.dispatch(UiIntent::CloseImportModal);
                                        },
                                    )
                                })
                                .child(text("关闭").text_size(ui_font_px(&theme)).text_color(
                                    if importing {
                                        theme.text_faint
                                    } else {
                                        theme.text
                                    },
                                )),
                        )
                        .child(
                            view()
                                .test_id("btn-import-sessions-confirm")
                                .h(px(34.))
                                .px(px(16.))
                                .rounded(theme.r_control)
                                .bg(if can_import { theme.brand } else { theme.inset })
                                .border_1()
                                .border_color(if can_import { theme.brand } else { theme.line })
                                .flex()
                                .items_center()
                                .when(can_import, |btn| {
                                    btn.cursor_pointer().on_press(move || {
                                        submit_import_selected_sessions(
                                            &cx_confirm,
                                            &state_confirm,
                                        );
                                    })
                                })
                                .child(
                                    text(SharedString::from(if importing {
                                        "导入中…".to_owned()
                                    } else if selected_count > 0 {
                                        format!("导入已选 ({selected_count})")
                                    } else {
                                        "导入已选".to_owned()
                                    }))
                                    .text_size(ui_font_px(&theme))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(
                                        if can_import {
                                            theme.brand_fg
                                        } else {
                                            theme.text_faint
                                        },
                                    ),
                                ),
                        ),
                )
                .into_element()
        })
    };

    let queued_barrier_host = {
        let cx_qb = cx.clone();
        let state_qb = Rc::clone(&state);
        dynamic(move || {
            let _ = state_qb.ui_rev.get();
            let _ = cx_qb.store.signals.transient_rev.get();
            let _ = cx_qb.store.signals.exhausted_commands_rev.get();
            let theme = current_theme();
            let active_batch_seq = {
                let imp = state_qb.import_sessions.borrow();
                if !imp.importing {
                    None
                } else {
                    imp.import_origin_target
                        .as_ref()
                        .map(|o| o.batch_seq)
                        .or_else(|| {
                            cx_qb
                                .store
                                .transient
                                .borrow()
                                .pending_import_batches
                                .back()
                                .copied()
                        })
                }
            };
            let is_queued = active_batch_seq
                .is_some_and(|seq| cx_qb.store.is_import_batch_queued_unaccepted(seq));
            if !is_queued {
                return view().into_element();
            }
            let manual_blocked = cx_qb.store.has_manual_blocked_write_head();
            let cx_withdraw = cx_qb.clone();
            let state_withdraw = Rc::clone(&state_qb);
            let cx_retry = cx_qb.clone();
            let hover_bg = theme.hover;

            view()
                .test_id("import-sessions-queued-barrier")
                .px(px(16.))
                .py(px(10.))
                .bg(theme.inset)
                .border_t_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    text(if manual_blocked {
                        "前序写命令正在等待人工处理，本次导入仍在排队未送达，可随时撤回或重试阻塞队列"
                    } else {
                        "核心命令队列繁忙，本次导入正在排队尚未送达，可随时撤回"
                    })
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(ui_font_px(&theme))
                    .text_color(theme.caution_ink),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .when(manual_blocked, |row| {
                            row.child(
                                view()
                                    .test_id("btn-import-retry-blocked-queue")
                                    .h(px(32.))
                                    .px(px(12.))
                                    .rounded(theme.r_control)
                                    .bg(theme.brand)
                                    .border_1()
                                    .border_color(theme.brand)
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_press(move || {
                                        cx_retry.dispatch(UiIntent::RetryExhaustedCommands);
                                    })
                                    .child(
                                        text("重试阻塞队列")
                                            .text_size(ui_font_px(&theme))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.brand_fg),
                                    ),
                            )
                        })
                        .child(
                            view()
                                .test_id("btn-import-withdraw-queued")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line_strong)
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    let _ = withdraw_queued_import_from_modal(
                                        &cx_withdraw,
                                        &state_withdraw,
                                    );
                                })
                                .child(
                                    text("撤回本次导入")
                                        .text_size(ui_font_px(&theme))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.bad_ink),
                                ),
                        ),
                )
                .into_element()
        })
    };

    let card = view()
        .test_id("import-sessions-modal-card")
        .relative()
        .w(move || px(import_modal_width(store_w.signals.viewport_width.get())))
        .max_w_full()
        .max_h(move || {
            px(import_modal_max_height(
                store_max_h.signals.viewport_height.get(),
            ))
        })
        .rounded(theme.r_shell)
        .bg(theme.floating)
        .border_1()
        .border_color(theme.line_strong)
        .shadow(theme.sh_overlay.clone())
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header_host)
        // Filter bar (engine tabs + current workspace toggle + search input + select-all button)
        .child(
            view()
                .test_id("import-sessions-filter-bar")
                .px(px(16.))
                .py(px(10.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(filter_chips_host)
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.))
                                .h(px(36.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    text("⌕")
                                        .text_size(ui_font_px(&theme))
                                        .text_color(theme.text_muted)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    input()
                                        .test_id("import-sessions-search-input")
                                        .flex_1()
                                        .min_w(px(0.))
                                        .h(px(32.))
                                        .bg(Hsla::transparent_black())
                                        .text_size(ui_primary_font_px(&theme))
                                        .text_color(theme.text)
                                        .placeholder(
                                            "搜索标题、工作区路径、会话 ID 或引擎…".to_owned(),
                                        )
                                        .placeholder_color(theme.text_faint)
                                        .caret_color(theme.brand)
                                        .auto_focus(true)
                                        .value(import_query_sig)
                                        .on_composition_change(move |comp: &Composition| {
                                            state_comp.import_sessions.borrow_mut().is_composing =
                                                comp.composing;
                                            sync_overlay_composing_flag(
                                                &cx_comp.store,
                                                &state_comp,
                                            );
                                        })
                                        .on_change(move |val: &str| {
                                            if state_change.import_query_sig.get_untracked() != val
                                            {
                                                state_change.import_query_sig.set(val.to_owned());
                                            }
                                            state_change.import_sessions.borrow_mut().query =
                                                val.to_owned();
                                            state_change.bump_ui();
                                        })
                                        .on_key_press(move |key: &str| {
                                            if key.eq_ignore_ascii_case("escape") {
                                                let _ = handle_import_modal_escape(
                                                    &cx_keypress,
                                                    &state_keypress,
                                                );
                                            }
                                        }),
                                ),
                        )
                        .child(select_all_host),
                ),
        )
        .child(body_host)
        .child(queued_barrier_host)
        .child(footer_host);

    // Strictly two sibling children: full-window scrim backdrop + centered foreground card.
    view()
        .test_id("slot-commands-213")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .child(
            view()
                .test_id("import-sessions-modal-backdrop")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .on_press(move || {
                    let imp = state_backdrop.import_sessions.borrow();
                    if !imp.importing && !imp.is_composing {
                        drop(imp);
                        cx_backdrop.dispatch(UiIntent::CloseImportModal);
                    }
                }),
        )
        .child(card)
        .into_element()
}

fn render_import_body(
    cx: &FeatureCtx,
    state: &Rc<CommandsFeatureState>,
    theme: &NshTheme,
) -> AnyElement {
    let imp = state.import_sessions.borrow();
    let filtered_indices = imp.filtered_indices();
    let total_count = imp.sessions.len();
    let scanning = imp.scanning;
    let importing = imp.importing;
    let skipped_count = imp.skipped_count;
    let skipped_samples_preview: Option<(String, bool)> = if imp.skipped_samples.is_empty() {
        None
    } else {
        let preview = imp
            .skipped_samples
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        Some((preview, imp.skipped_samples.len() > 2))
    };
    let hover_bg = theme.hover;
    let store_list_h = Rc::clone(&cx.store);

    let mut wrapper = view().flex_1().min_h(px(0.)).flex().flex_col();

    if skipped_count > 0 {
        wrapper = wrapper.child(
            view()
                .test_id("import-sessions-skipped-notice")
                .px(px(16.))
                .py(px(8.))
                .bg(theme.inset)
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            text("!")
                                .text_size(ui_font_px(theme))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.caution_ink)
                                .flex_shrink_0(),
                        )
                        .child(
                            text(SharedString::from(format!(
                                "已安全跳过 {skipped_count} 个损坏、空或无法解析的外部文件（只读扫描未修改任何源文件）"
                            )))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_font_px(theme))
                            .text_color(theme.caution_ink),
                        ),
                )
                .when_some(skipped_samples_preview, |el, (sample_paths, has_more)| {
                    el.child(
                        view()
                            .test_id("import-skipped-samples-row")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .min_w(px(0.))
                            .child(
                                text("样本：")
                                    .flex_shrink_0()
                                    .text_size(ui_font_px(theme))
                                    .text_color(theme.text_faint),
                            )
                            .child(
                                text(SharedString::from(sample_paths))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(code_font_px(theme))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_color(theme.text_faint),
                            )
                            .when(has_more, |row| {
                                row.child(
                                    text("等")
                                        .flex_shrink_0()
                                        .text_size(ui_font_px(theme))
                                        .text_color(theme.text_faint),
                                )
                            }),
                    )
                }),
        );
    }

    let mut rows_col = view().flex().flex_col().gap(px(6.)).px(px(12.)).py(px(10.));

    if scanning && imp.sessions.is_empty() {
        rows_col = rows_col.child(
            view()
                .test_id("import-sessions-scanning-empty")
                .py(px(40.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text("正在只读扫描 Codex / agy / Pi 本地会话目录…")
                        .text_size(ui_font_px(theme))
                        .text_color(theme.text_muted),
                ),
        );
    } else if !scanning && filtered_indices.is_empty() {
        rows_col = rows_col.child(
            view()
                .test_id("import-sessions-empty")
                .py(px(36.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(
                    text(if total_count == 0 {
                        "未在本机默认目录发现可导入的历史会话"
                    } else {
                        "当前筛选条件下没有匹配的本地会话"
                    })
                    .text_size(ui_font_px(theme))
                    .text_color(theme.text_muted),
                )
                .child(
                    text("~/.codex/sessions · ~/.gemini/antigravity-cli · ~/.pi/agent/sessions")
                        .text_size(code_font_px(theme))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_color(theme.text_faint),
                ),
        );
    } else {
        for idx in filtered_indices {
            let Some(session) = imp.sessions.get(idx) else {
                continue;
            };
            let key = session.dedupe_key();
            let selected = imp.selected_keys.contains(&key);
            let already_imported = session.already_imported;
            let archived_hint = session.existing_thread_archived;
            let existing_tid = session.existing_thread_id.clone();
            let unimportable_reason = session.unimportable_reason.clone();
            let importable = session.is_importable();
            let harness = session.harness;
            let ext_id = session.external_session_id.clone();
            let title = session.title.clone();
            let ws_display = if session.workspace_path.is_empty() {
                "（缺少工作区路径，无法自动归属）".to_owned()
            } else {
                session.workspace_path.clone()
            };
            let msg_label = format!("{} 条消息", session.message_count);
            let updated_label = session.updated_label.clone();
            let row_id = format!("import-session-row-{}-{idx}", harness.code());

            let state_row = Rc::clone(state);
            let cx_open = cx.clone();
            let state_open = Rc::clone(state);

            let indicator_glyph = if already_imported {
                "✓"
            } else if !importable {
                "!"
            } else if selected {
                "☑"
            } else {
                "☐"
            };
            let indicator_color = if already_imported {
                theme.good_ink
            } else if !importable {
                theme.text_faint
            } else if selected {
                theme.brand
            } else {
                theme.text_muted
            };

            let row_el = view()
                .test_id(&row_id)
                .px(px(12.))
                .py(px(10.))
                .rounded(theme.r_control)
                .bg(if selected {
                    theme.accent_soft
                } else if already_imported || !importable {
                    theme.inset
                } else {
                    theme.raised
                })
                .border_1()
                .border_color(if selected { theme.brand } else { theme.line })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .when(importable && !importing, |row| {
                    let ext_id_c = ext_id.clone();
                    row.cursor_pointer()
                        .when(!selected, |r| r.hover(move |s| s.bg(hover_bg)))
                        .on_press(move || {
                            state_row
                                .import_sessions
                                .borrow_mut()
                                .toggle_selection(harness, &ext_id_c);
                            state_row.bump_ui();
                        })
                })
                .when(
                    already_imported && existing_tid.is_some() && !importing,
                    |row| {
                        let tid = existing_tid.clone().unwrap_or_default();
                        row.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                open_imported_thread_from_modal(
                                    &cx_open,
                                    &state_open,
                                    tid.clone(),
                                    archived_hint,
                                );
                            })
                    },
                )
                .child(
                    text(indicator_glyph)
                        .w(px(20.))
                        .text_size(ui_font_px(theme))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(indicator_color)
                        .flex_shrink_0(),
                )
                .child(render_harness_badge(theme, harness))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            text(SharedString::from(title))
                                .truncate()
                                .text_size(ui_font_px(theme))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if already_imported || !importable {
                                    theme.text_muted
                                } else {
                                    theme.text
                                }),
                        )
                        .child(if session.workspace_path.is_empty() {
                            text(SharedString::from(ws_display))
                                .truncate()
                                .text_size(ui_font_px(theme))
                                .text_color(theme.text_faint)
                                .into_element()
                        } else {
                            text(SharedString::from(ws_display))
                                .truncate()
                                .text_size(code_font_px(theme))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_color(theme.text_faint)
                                .into_element()
                        }),
                )
                .child(
                    view()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(3.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .when(already_imported, |meta| {
                                    meta.child(
                                        view()
                                            .px(px(8.))
                                            .py(px(1.))
                                            .rounded(theme.r_chip)
                                            .bg(theme.inset)
                                            .border_1()
                                            .border_color(if archived_hint {
                                                theme.line_strong
                                            } else {
                                                theme.good
                                            })
                                            .child(
                                                text(if archived_hint {
                                                    "已导入 · 已归档"
                                                } else {
                                                    "已导入 · 打开"
                                                })
                                                .text_size(ui_font_px(theme))
                                                .text_color(if archived_hint {
                                                    theme.text_muted
                                                } else {
                                                    theme.good_ink
                                                }),
                                            ),
                                    )
                                })
                                .when_some(unimportable_reason, |meta, reason| {
                                    meta.child(
                                        view()
                                            .px(px(8.))
                                            .py(px(1.))
                                            .rounded(theme.r_chip)
                                            .bg(theme.inset)
                                            .border_1()
                                            .border_color(theme.line)
                                            .child(
                                                text(SharedString::from(reason))
                                                    .text_size(ui_font_px(theme))
                                                    .text_color(theme.text_faint),
                                            ),
                                    )
                                })
                                .child(
                                    text(SharedString::from(msg_label))
                                        .text_size(ui_font_px(theme))
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(
                            text(SharedString::from(updated_label))
                                .text_size(ui_font_px(theme))
                                .text_color(theme.text_faint),
                        ),
                );

            rows_col = rows_col.child(row_el);
        }
    }

    wrapper
        .child(
            scroll()
                .test_id("import-sessions-list-scroll")
                .w_full()
                .flex_1()
                .min_h(px(180.))
                .max_h(move || {
                    px(import_list_max_height(
                        store_list_h.signals.viewport_height.get(),
                    ))
                })
                .child(rows_col),
        )
        .into_element()
}
