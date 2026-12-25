//! `WorkbenchShell` cross-engine in-place handoff controllers (`WO-154`):
//! - Commit-on-Send staging (`staged_handoff`, `0` SQL writes until send/retry)
//! - Highlight linkage to the bottom Composer native searchable model & thinking selectors
//! - Pure dual-choice return flow (`return_dual_choice`) for returning to an earlier engine
//! - Rate-limit tail card actions & Quota popover `relay` slot actions
//! - Divider expansion toggle & episode jump-back navigation

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use gpui::Context;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    HandoffMode, HarnessKind, SwitchAvailabilityGate, ThinkingLevel, ThreadRunState,
    display_harness_name, short_harness_badge,
};

use super::WorkbenchShell;
use crate::composer::{
    ComposerHandoffState, ComposerPopupMenu, ReturnDualChoiceState, StagedHandoffTarget,
    evaluate_switch_availability_gate,
};

const NATIVE_HIGHLIGHT_DURATION: Duration = Duration::from_millis(2400);

impl WorkbenchShell {
    /// Computes the current [`SwitchAvailabilityGate`] for the active thread.
    pub(crate) fn current_switch_availability_gate(&self) -> SwitchAvailabilityGate {
        if self.store.active_remote_thread.is_some()
            || self.store.remote_new_thread_draft.is_some()
        {
            return SwitchAvailabilityGate::DisabledRemotePeer;
        }
        let Some(active) = self.store.active_thread() else {
            return SwitchAvailabilityGate::Available;
        };
        let is_archived = self.store.is_viewing_archived_thread()
            || self.store.is_thread_archived(&active.id);
        let has_pending = active.has_pending_interactions()
            || active.state == ThreadRunState::NeedsAttention;
        let has_bg = active.harness == HarnessKind::Agy
            && self.store.agy_background_status_for(&active.id).is_some_and(
                |bg| {
                    bg.keepalive_active
                        || bg.detached_task_count > 0
                        || bg.running_subagent_count > 0
                        || bg.wake_observing
                },
            );
        let is_running = active.state.is_running() && !has_bg;
        evaluate_switch_availability_gate(false, is_archived, is_running, has_pending, has_bg)
    }

    /// Returns the active uncommitted Commit-on-Send handoff target if it matches `thread_id`.
    pub(crate) fn staged_handoff_for(&self, thread_id: &str) -> Option<&StagedHandoffTarget> {
        self.staged_handoff
            .as_ref()
            .filter(|s| s.source_thread_id == thread_id)
    }

    /// Builds the per-frame [`ComposerHandoffState`] pushed into GPUI globals for
    /// `render_composer_card` and `usage_bar::render_usage_metrics_popover`.
    pub(super) fn build_composer_handoff_state(&self, cx: &gpui::App) -> ComposerHandoffState {
        let active_tid = if self.store.active_remote_thread.is_none() {
            self.store.active_thread_id.clone()
        } else {
            None
        };
        let committed_harness = self.store.active_harness();
        let switch_gate = self.current_switch_availability_gate();
        let staged_target = active_tid
            .as_deref()
            .and_then(|tid| self.staged_handoff_for(tid))
            .cloned();
        let mut earlier_harnesses = BTreeSet::new();
        if let Some(tid) = active_tid.as_deref()
            && let Some(chain) = self.store.handoff_chain_for_thread(tid)
        {
            for seg in &chain.segments {
                if seg.harness != committed_harness && seg.thread_id != chain.head_thread_id {
                    earlier_harnesses.insert(seg.harness);
                }
            }
        }
        let quota_recovered_banner = active_tid
            .as_deref()
            .filter(|_| switch_gate.is_available())
            .and_then(|tid| self.store.quota_recovered_banner_for_thread(tid))
            .cloned();
        let native_controls_highlighted = self
            .handoff_native_highlight_until
            .is_some_and(|until| Instant::now() < until);
        let model_search_query = self.model_search_input.read(cx).value().to_string();

        let mut default_model_labels = BTreeMap::new();
        for h in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
            let (_, label, _) = self.resolve_default_model_and_thinking_for_harness(h);
            default_model_labels.insert(h, label);
        }

        ComposerHandoffState {
            active_thread_id: active_tid,
            committed_harness,
            switch_gate,
            staged_target,
            earlier_harnesses,
            quota_recovered_banner,
            return_dual_choice: self.return_dual_choice.clone(),
            native_controls_highlighted,
            model_search_input: Some(self.model_search_input.clone()),
            model_search_query,
            default_model_labels,
        }
    }

    pub(crate) fn resolve_default_model_and_thinking_for_harness(
        &self,
        harness: HarnessKind,
    ) -> (Option<String>, String, ThinkingLevel) {
        // Prefer the engine's last model in this chain if it participated earlier, else global defaults.
        let chain_prev = self
            .store
            .active_thread_id
            .as_deref()
            .and_then(|tid| self.store.handoff_chain_for_thread(tid))
            .and_then(|chain| chain.earlier_segment_for(harness));
        let cfg = self.store.harness_defaults.get(&harness);
        let model_id = chain_prev
            .and_then(|s| s.model_id.clone())
            .or_else(|| cfg.and_then(|c| c.model_id.clone()))
            .or_else(|| {
                self.store
                    .available_models
                    .iter()
                    .find(|m| m.harness == harness)
                    .map(|m| m.id.clone())
            });
        let model_label = model_id
            .as_deref()
            .and_then(|mid| {
                self.store
                    .available_models
                    .iter()
                    .find(|m| m.harness == harness && m.id == mid)
                    .map(|m| m.label.clone())
                    .or_else(|| Some(mid.to_string()))
            })
            .unwrap_or_else(|| format!("{} 默认", short_harness_badge(harness)));
        let thinking = chain_prev
            .and_then(|s| s.thinking_level)
            .or_else(|| cfg.and_then(|c| c.thinking_level))
            .unwrap_or(ThinkingLevel::High);
        (model_id, model_label, thinking)
    }

    pub(crate) fn is_handoff_divider_expanded(&self, edge_id: &str) -> bool {
        self.expanded_handoff_dividers.contains(edge_id)
    }

    pub(crate) fn toggle_handoff_divider_expanded(
        &mut self,
        edge_id: String,
        cx: &mut Context<Self>,
    ) {
        if !self.expanded_handoff_dividers.remove(&edge_id) {
            self.expanded_handoff_dividers.insert(edge_id.clone());
        }
        // Remeasure the row carrying this divider so the virtual list resizes immediately.
        if let Some(thread) = self.store.active_display_thread() {
            if let Some(anchor_item_id) = self
                .store
                .stitched_divider_before_item
                .iter()
                .find_map(|(item_id, edge)| (edge.id == edge_id).then_some(item_id.as_str()))
                && let Some(raw_idx) = thread
                    .transcript
                    .iter()
                    .position(|it| it.id() == anchor_item_id)
            {
                self.transcript
                    .remeasure_transcript_item_in_thread(thread, raw_idx);
            } else {
                self.transcript.remeasure_last_display_row();
            }
        }
        cx.notify();
    }

    /// Scrolls cleanly to the last item of the episode immediately preceding `edge_id`.
    pub(crate) fn jump_to_previous_handoff_episode(
        &mut self,
        edge_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(active_tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(chain) = self.store.handoff_chain_for_thread(&active_tid) else {
            return;
        };
        let Some(edge_idx) = chain.edges.iter().position(|e| e.id == edge_id) else {
            return;
        };
        self.jump_to_handoff_episode_index(edge_idx, cx);
    }

    /// Scrolls cleanly to the first item of `episode_index` inside the stitched active timeline.
    pub(crate) fn jump_to_handoff_episode_index(
        &mut self,
        episode_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.store.active_display_thread().cloned() else {
            return;
        };
        let target_raw_idx = thread.transcript.iter().position(|item| {
            if let Some(origin) = self.store.stitched_item_origins.get(item.id()) {
                origin.episode_index == episode_index
            } else {
                let tail_ep_idx = self
                    .store
                    .handoff_chain_for_thread(&thread.id)
                    .map(|c| c.episodes.len().saturating_sub(1))
                    .unwrap_or(0);
                tail_ep_idx == episode_index
            }
        });
        if let Some(raw_idx) = target_raw_idx {
            let _ = self
                .transcript
                .scroll_to_transcript_item_in_thread(&thread, raw_idx, true);
            cx.notify();
        }
    }

    pub(crate) fn is_rate_limit_backup_dropdown_open(&self) -> bool {
        self.rate_limit_backup_dropdown_open
    }

    pub(crate) fn is_rate_limit_handoff_dispatching(&self) -> bool {
        self.rate_limit_handoff_dispatching
    }

    pub(crate) fn toggle_rate_limit_backup_dropdown(&mut self, cx: &mut Context<Self>) {
        self.rate_limit_backup_dropdown_open = !self.rate_limit_backup_dropdown_open;
        if self.rate_limit_backup_dropdown_open {
            self.composer_menu = None;
            self.return_dual_choice = None;
        }
        cx.notify();
    }

    /// Highlights the bottom Composer native searchable Model & Thinking buttons briefly after
    /// switching target engine from ANY entry point (Quota panel / RateLimit card / Composer).
    pub(crate) fn trigger_handoff_native_controls_highlight(&mut self, cx: &mut Context<Self>) {
        self.handoff_native_highlight_until = Some(Instant::now() + NATIVE_HIGHLIGHT_DURATION);
        self.handoff_native_highlight_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(NATIVE_HIGHLIGHT_DURATION + Duration::from_millis(40))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .handoff_native_highlight_until
                    .is_some_and(|until| Instant::now() >= until)
                {
                    this.handoff_native_highlight_until = None;
                    this.handoff_native_highlight_task = None;
                    cx.notify();
                }
            });
        }));
    }

    fn stage_handoff_target_for_active(
        &mut self,
        target_harness: HarnessKind,
        mode: HandoffMode,
        from_rate_limit_partial: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(active_tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let gate = self.current_switch_availability_gate();
        if let Some(tip) = gate.disabled_tooltip() {
            self.show_toast(crate::theme::ToastTone::Info, tip, cx);
            cx.notify();
            return;
        }
        let has_earlier = self
            .store
            .handoff_chain_for_thread(&active_tid)
            .and_then(|c| c.earlier_segment_for(target_harness))
            .is_some();
        let (model_id, model_label, thinking_level) =
            self.resolve_default_model_and_thinking_for_harness(target_harness);

        // Lazily hydrate live model catalog for the target engine if not yet synced (e.g. Pi's 248 models).
        if !self.store.available_models.iter().any(|m| m.harness == target_harness) {
            let _ = self.try_dispatch_core_command(UiCommand::RefreshModels {
                harness: target_harness,
            });
        }

        self.staged_handoff = Some(StagedHandoffTarget {
            source_thread_id: active_tid,
            target_harness,
            model_id,
            model_label: model_label.clone(),
            thinking_level,
            handoff_mode: if has_earlier {
                mode
            } else {
                HandoffMode::FreshThread
            },
            has_earlier_session: has_earlier,
            from_rate_limit_partial,
        });
        self.composer_menu = None;
        self.return_dual_choice = None;
        self.rate_limit_backup_dropdown_open = false;
        self.trigger_handoff_native_controls_highlight(cx);
        self.show_toast(
            crate::theme::ToastTone::Info,
            format!(
                "已暂存 {}（{} · {}），可点底部原生控件搜改模型",
                short_harness_badge(target_harness),
                model_label,
                thinking_level.label()
            ),
            cx,
        );
        cx.notify();
    }

    /// Handles picking an engine inside the active-thread Composer harness picker (`BottomDock`).
    pub(crate) fn pick_active_thread_handoff_harness(
        &mut self,
        target_harness: HarnessKind,
        cx: &mut Context<Self>,
    ) {
        self.composer_menu = None;
        let committed = self.store.active_harness();
        if target_harness == committed {
            self.staged_handoff = None;
            self.return_dual_choice = None;
            self.show_toast(
                crate::theme::ToastTone::Info,
                "已切回当前引擎，待接力暂存已清除",
                cx,
            );
            cx.notify();
            return;
        }
        if let Some(tid) = self.store.active_thread_id.clone()
            && let Some(chain) = self.store.handoff_chain_for_thread(&tid).cloned()
            && let Some(earlier) = chain.earlier_segment_for(target_harness)
        {
            let missed = chain.missed_turns_since_thread(&earlier.thread_id);
            let banner = self.store.quota_recovered_banner_for_thread(&tid);
            let changed_files_count = banner
                .filter(|b| b.recovered_harness == target_harness)
                .map(|b| b.changed_files_count)
                .unwrap_or_else(|| {
                    self.store
                        .active_thread()
                        .map(|t| t.turn_changes.len())
                        .unwrap_or(0)
                });
            let workspace_drifted = changed_files_count > 0;
            self.return_dual_choice = Some(ReturnDualChoiceState {
                target_harness,
                earlier_thread_id: earlier.thread_id.clone(),
                missed_turns_count: missed,
                changed_files_count,
                workspace_drifted,
                selected_mode: if workspace_drifted {
                    HandoffMode::FreshThread
                } else {
                    HandoffMode::ResumeExisting
                },
            });
            cx.notify();
            return;
        }
        self.stage_handoff_target_for_active(target_harness, HandoffMode::FreshThread, None, cx);
    }

    /// Entry point from the WO-148 Quota popover `relay` slot.
    pub(crate) fn stage_handoff_from_quota_panel(
        &mut self,
        target_harness: HarnessKind,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_usage_popover(cx);
        self.pick_active_thread_handoff_harness(target_harness, cx);
    }

    /// Entry point from the stream-tail `RateLimitNoticeCard` engine-only dropdown.
    pub(crate) fn stage_handoff_from_rate_limit(
        &mut self,
        target_harness: HarnessKind,
        is_partial: bool,
        cx: &mut Context<Self>,
    ) {
        self.stage_handoff_target_for_active(
            target_harness,
            HandoffMode::FreshThread,
            Some(is_partial),
            cx,
        );
    }

    pub(crate) fn set_staged_handoff_mode(&mut self, mode: HandoffMode, cx: &mut Context<Self>) {
        if let Some(ref mut staged) = self.staged_handoff {
            staged.handoff_mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn cancel_staged_handoff(&mut self, cx: &mut Context<Self>) {
        self.staged_handoff = None;
        self.return_dual_choice = None;
        cx.notify();
    }

    pub(crate) fn execute_staged_rate_limit_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(staged) = self.staged_handoff.clone() else {
            return;
        };
        self.commit_rate_limit_handoff(
            staged.source_thread_id,
            staged.target_harness,
            staged.model_id,
            Some(staged.thinking_level),
            staged.handoff_mode,
            cx,
        );
    }

    pub(crate) fn commit_rate_limit_handoff(
        &mut self,
        source_thread_id: String,
        target_harness: HarnessKind,
        model_id: Option<String>,
        thinking_level: Option<ThinkingLevel>,
        handoff_mode: HandoffMode,
        cx: &mut Context<Self>,
    ) {
        if self.rate_limit_handoff_dispatching {
            return;
        }
        self.rate_limit_backup_dropdown_open = false;
        self.composer_menu = None;
        self.return_dual_choice = None;
        if self.core_handle.is_some() {
            self.rate_limit_handoff_dispatching = true;
            if let Err(err) = self.try_dispatch_core_command(UiCommand::HandoffRateLimitTurn {
                source_thread_id,
                target_harness,
                model_id,
                thinking_level,
                handoff_mode,
            }) {
                self.rate_limit_handoff_dispatching = false;
                self.show_toast(crate::theme::ToastTone::Error, err, cx);
            }
        } else {
            self.show_toast(
                crate::theme::ToastTone::Info,
                format!("回放模式已触发切至 {} 接力", display_harness_name(target_harness)),
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn dismiss_rate_limit_notice(
        &mut self,
        thread_id: String,
        cx: &mut Context<Self>,
    ) {
        self.rate_limit_backup_dropdown_open = false;
        self.store
            .apply_rate_limit_notice_updated(thread_id.clone(), None);
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::DismissRateLimitNotice { thread_id });
        }
        cx.notify();
    }

    pub(crate) fn open_usage_settings_or_quota(&mut self, cx: &mut Context<Self>) {
        self.rate_limit_backup_dropdown_open = false;
        self.open_settings(Some(crate::settings::SettingsSection::Usage), cx);
    }

    pub(crate) fn open_return_dual_choice_from_banner(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(banner) = self.store.quota_recovered_banner_for_thread(&tid).cloned() else {
            return;
        };
        self.composer_menu = None;
        self.rate_limit_backup_dropdown_open = false;
        self.return_dual_choice = Some(ReturnDualChoiceState {
            target_harness: banner.recovered_harness,
            earlier_thread_id: banner.earlier_thread_id,
            missed_turns_count: banner.missed_turns_count,
            changed_files_count: banner.changed_files_count,
            workspace_drifted: banner.workspace_drifted,
            selected_mode: banner.recommended_mode,
        });
        cx.notify();
    }

    pub(crate) fn select_return_dual_choice_mode(
        &mut self,
        mode: HandoffMode,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut dual) = self.return_dual_choice {
            dual.selected_mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn dismiss_return_dual_choice(&mut self, cx: &mut Context<Self>) {
        self.return_dual_choice = None;
        cx.notify();
    }

    pub(crate) fn confirm_return_dual_choice_stage(&mut self, cx: &mut Context<Self>) {
        let Some(dual) = self.return_dual_choice.take() else {
            return;
        };
        self.stage_handoff_target_for_active(dual.target_harness, dual.selected_mode, None, cx);
    }

    pub(crate) fn dismiss_quota_recovered_banner(
        &mut self,
        chain_id: String,
        cycle_key: String,
        cx: &mut Context<Self>,
    ) {
        self.return_dual_choice = None;
        self.store
            .apply_quota_recovered_banner_updated(chain_id.clone(), None);
        if self.core_handle.is_some() {
            self.dispatch_core_command(UiCommand::DismissQuotaRecoveredBanner {
                chain_id,
                cycle_key,
            });
        }
        cx.notify();
    }

    /// Keyboard shortcut `Ctrl+Alt+H` toggling the active-thread Composer engine picker.
    pub(crate) fn toggle_composer_handoff_shortcut(&mut self, cx: &mut Context<Self>) {
        let gate = self.current_switch_availability_gate();
        if let Some(tip) = gate.disabled_tooltip() {
            self.show_toast(crate::theme::ToastTone::Info, tip, cx);
            cx.notify();
            return;
        }
        self.return_dual_choice = None;
        self.rate_limit_backup_dropdown_open = false;
        self.toggle_composer_menu(ComposerPopupMenu::Harness, cx);
    }
}
