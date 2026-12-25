//! Unified `/` command / skill / template autocomplete overlay and 3-field prompt template
//! manager modal (`WO-208`, `V3-10`, `WO-009`).
//!
//! - Lists installed Skills, built-in/harness commands, `agy` live/cached ACP commands (with
//!   default-folded high-cost commands `/swarm`, `/teamwork`, `/run-workflow`, `/boost`), and
//!   user-authored 3-field local templates (`harness`, `model`, `thinking`).
//! - Selecting an entry renders a confirmed slash chip and strips only the triggering `/query`.
//! - Template manager modal persists via `UiCommand::{UpsertSlashTemplate, DeleteSlashTemplate}`
//!   with explicit `dangerous_confirm` confirmation on deletion, and stays bidirectionally synced
//!   with `214` via `CoreEvent::SlashTemplatesUpdated`.
//! - All overlay/modal/confirm visibility changes synchronize `store.overlays` + `signals.overlay_rev`.

use std::path::Path;
use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    AgyCommandsSource, AgySlashCommand, HarnessKind, SlashMenuItem, SlashMenuProjection,
    SlashPromptTemplate, SlashSkillEntry, SlashSkillSource, SlashTriggerMatch, ThinkingLevel,
    builtin_slash_commands_for_harness, detect_slash_trigger, format_skill_invocation_text,
    scan_installed_skills, validate_slash_template_name,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{DraftMutation, DraftTarget, FeatureCtx, UiIntent};
use crate::store::UiStore;
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, with_neutral_focus};

use super::popovers::{clamp_composer_popover_list_max_height, resolve_effective_thread_config};
use super::state::ComposerRuntime;

/// Kind of confirmed `/` chip attached to a composer draft (`WO-063`, `WO-009`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmedSlashKind {
    AgyCommand,
    HarnessCommand {
        harness: HarnessKind,
    },
    Skill {
        source: SlashSkillSource,
    },
    LocalTemplate {
        body: String,
        config_summary: Option<String>,
    },
}

/// Confirmed `/` command selected from the autocomplete overlay (never populated by raw typing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedSlashCommand {
    pub name: String,
    pub kind: ConfirmedSlashKind,
}

impl ConfirmedSlashCommand {
    pub fn display_command(&self) -> String {
        format!("/{}", self.name)
    }

    pub fn kind_badge(&self) -> &'static str {
        match &self.kind {
            ConfirmedSlashKind::AgyCommand => "agy 指令",
            ConfirmedSlashKind::HarnessCommand { harness } => match harness {
                HarnessKind::Codex => "Codex 指令",
                HarnessKind::Pi => "Pi 指令",
                HarnessKind::Agy => "agy 指令",
            },
            ConfirmedSlashKind::Skill { source } => source.badge_label(),
            ConfirmedSlashKind::LocalTemplate { .. } => "模板",
        }
    }

    pub fn config_summary(&self) -> Option<&str> {
        match &self.kind {
            ConfirmedSlashKind::LocalTemplate { config_summary, .. } => config_summary.as_deref(),
            _ => None,
        }
    }

    /// Combines this confirmed slash chip with `body_text` formatted for `harness`.
    pub fn compose_submit_text_for_harness(&self, harness: HarnessKind, body_text: &str) -> String {
        match &self.kind {
            ConfirmedSlashKind::AgyCommand | ConfirmedSlashKind::HarnessCommand { .. } => {
                if body_text.trim().is_empty() {
                    format!("/{}", self.name)
                } else {
                    format!("/{} {}", self.name, body_text.trim_start())
                }
            }
            ConfirmedSlashKind::Skill { .. } => {
                format_skill_invocation_text(harness, &self.name, body_text)
            }
            ConfirmedSlashKind::LocalTemplate { body, .. } => {
                if body_text.trim().is_empty() {
                    body.clone()
                } else {
                    format!("{}\n\n{}", body.trim_end(), body_text.trim())
                }
            }
        }
    }
}

/// Removes the triggering `/query` span cleanly when confirming a `/` chip.
pub fn strip_slash_trigger_for_chip(
    current_text: &str,
    trigger: Option<&SlashTriggerMatch>,
) -> String {
    let Some(tr) = trigger else {
        return current_text.to_owned();
    };
    let start = tr.start_byte.min(current_text.len());
    let end = tr.end_byte.min(current_text.len()).max(start);
    let before = &current_text[..start];
    let after = &current_text[end..];
    if before.is_empty() {
        after.strip_prefix(' ').unwrap_or(after).to_owned()
    } else if after.is_empty() {
        before.strip_suffix(' ').unwrap_or(before).to_owned()
    } else if before.ends_with(char::is_whitespace) && after.starts_with(' ') {
        format!("{before}{}", &after[1..])
    } else {
        format!("{before}{after}")
    }
}

/// Mutable state for the `/` autocomplete overlay.
#[derive(Debug, Clone, Default)]
pub struct SlashOverlayState {
    pub open: bool,
    pub trigger: Option<SlashTriggerMatch>,
    pub projection: SlashMenuProjection,
    pub selected_index: usize,
    pub folded_manually_expanded: bool,
    pub installed_skills: Vec<SlashSkillEntry>,
    pub is_scanning_skills: bool,
    pub dismissed_for_text: Option<String>,
}

/// Mutable state for the 3-field `/` prompt template manager modal (`V3-10`).
#[derive(Debug, Clone, Default)]
pub struct SlashTemplateModalState {
    pub open: bool,
    pub editing_original_name: Option<String>,
    pub name_value: String,
    pub description_value: String,
    pub model_value: String,
    pub body_value: String,
    pub selected_harness: Option<HarnessKind>,
    pub selected_thinking: Option<ThinkingLevel>,
    pub feedback: Option<(bool, String)>,
    /// Name of the template awaiting explicit `dangerous_confirm` deletion.
    pub pending_delete_confirm: Option<String>,
}

impl SlashTemplateModalState {
    pub fn reset_for_new(&mut self) {
        self.editing_original_name = None;
        self.name_value.clear();
        self.description_value.clear();
        self.model_value.clear();
        self.body_value.clear();
        self.selected_harness = None;
        self.selected_thinking = None;
        self.feedback = None;
        self.pending_delete_confirm = None;
    }

    pub fn load_template(&mut self, tpl: &SlashPromptTemplate) {
        self.editing_original_name = Some(tpl.name.clone());
        self.name_value = tpl.name.clone();
        self.description_value = tpl.description.clone();
        self.model_value = tpl.model.clone().unwrap_or_default();
        self.body_value = tpl.body.clone();
        self.selected_harness = tpl.harness;
        self.selected_thinking = tpl.thinking;
        self.feedback = None;
        self.pending_delete_confirm = None;
    }

    /// Validates the modal form strictly into a 3-field [`SlashPromptTemplate`].
    pub fn build_validated_template(&self) -> Result<SlashPromptTemplate, String> {
        let name = validate_slash_template_name(&self.name_value)?;
        let model = {
            let trimmed = self.model_value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        SlashPromptTemplate {
            name,
            description: self.description_value.trim().to_owned(),
            body: self.body_value.clone(),
            harness: self.selected_harness,
            model,
            thinking: self.selected_thinking,
        }
        .validated()
    }
}

/// Converts a UTF-16 selection offset inside `text` to a safe UTF-8 byte offset.
pub fn utf16_offset_to_utf8_byte(text: &str, utf16_offset: u32) -> usize {
    let target = utf16_offset as usize;
    let mut acc = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if acc >= target {
            return byte_idx;
        }
        acc += ch.len_utf16();
    }
    text.len()
}

/// Resolves the live or workspace-cached `agy` slash commands from `WorkbenchStore`.
pub fn resolve_agy_commands(store: &UiStore) -> (Vec<AgySlashCommand>, AgyCommandsSource) {
    let model = store.model.borrow();
    if let Some(tid) = model.active_thread_id.as_deref()
        && let Some(cmds) = model.agy_thread_commands.get(tid)
        && !cmds.is_empty()
    {
        return ((**cmds).clone(), AgyCommandsSource::LiveSession);
    }
    let ws_id = model
        .active_thread_workspace()
        .map(|w| w.id.as_str())
        .unwrap_or(model.active_workspace_id.as_str());
    if let Some(cmds) = model.agy_workspace_commands.get(ws_id)
        && !cmds.is_empty()
    {
        return ((**cmds).clone(), AgyCommandsSource::WorkspaceCache);
    }
    (Vec::new(), AgyCommandsSource::Empty)
}

/// Recomputes the `/` autocomplete overlay visibility and grouped projection from `(text, cursor_utf16)`.
pub fn update_slash_trigger_from_draft(
    store: &UiStore,
    runtime: &ComposerRuntime,
    text: &str,
    cursor_utf16: u32,
) {
    let is_composing = runtime.state.borrow().composing;
    if is_composing {
        close_slash_menu(store, runtime);
        return;
    }

    let cursor_byte = utf16_offset_to_utf8_byte(text, cursor_utf16);
    let Some(trigger) = detect_slash_trigger(text, cursor_byte) else {
        close_slash_menu(store, runtime);
        return;
    };

    if runtime
        .state
        .borrow()
        .slash_overlay
        .dismissed_for_text
        .as_deref()
        == Some(text)
    {
        return;
    }

    let (harness, templates, workspace_root) = {
        let model = store.model.borrow();
        let ws_root = model
            .active_thread_workspace()
            .or_else(|| model.active_workspace())
            .map(|w| w.path.clone());
        (
            model.active_harness(),
            model.slash_templates.clone(),
            ws_root,
        )
    };
    let (agy_commands, agy_source) = resolve_agy_commands(store);
    let harness_commands = builtin_slash_commands_for_harness(harness);

    let (skills, is_scanning, folded_expanded) = {
        let mut st = runtime.state.borrow_mut();
        if st.slash_overlay.installed_skills.is_empty() && !st.slash_overlay.is_scanning_skills {
            let ws_path = workspace_root.as_deref().map(Path::new);
            st.slash_overlay.installed_skills = scan_installed_skills(ws_path);
        }
        (
            st.slash_overlay.installed_skills.clone(),
            st.slash_overlay.is_scanning_skills,
            st.slash_overlay.folded_manually_expanded,
        )
    };

    let projection = SlashMenuProjection::build_unified(
        &trigger.query,
        Some(harness),
        &templates,
        &skills,
        &harness_commands,
        &agy_commands,
        agy_source,
        is_scanning,
        folded_expanded,
    );
    let item_count = projection.selectable_items().len();

    {
        let mut st = runtime.state.borrow_mut();
        st.slash_overlay.open = true;
        st.slash_overlay.trigger = Some(trigger);
        st.slash_overlay.projection = projection;
        st.slash_overlay.selected_index = if item_count == 0 {
            0
        } else {
            st.slash_overlay.selected_index.min(item_count - 1)
        };
        st.slash_overlay.dismissed_for_text = None;
        // Close mutually exclusive mention menu & toolbar/usage popovers when `/` activates (`P2-6`).
        st.mention_overlay.open = false;
        st.open_popover = None;
    }
    runtime.bump_overlay_local(store);
}

/// Closes the `/` autocomplete overlay and synchronizes `store.overlays`.
pub fn close_slash_menu(store: &UiStore, runtime: &ComposerRuntime) {
    let was_open = {
        let mut st = runtime.state.borrow_mut();
        let prev = st.slash_overlay.open;
        st.slash_overlay.open = false;
        st.slash_overlay.trigger = None;
        prev
    };
    if was_open {
        runtime.bump_overlay_local(store);
    }
}

/// Moves the selected index inside the `/` overlay (`delta = -1` or `+1`).
pub fn move_slash_selection(store: &UiStore, runtime: &ComposerRuntime, delta: isize) -> bool {
    let mut st = runtime.state.borrow_mut();
    if !st.slash_overlay.open {
        return false;
    }
    let total = st.slash_overlay.projection.selectable_items().len();
    if total == 0 {
        return false;
    }
    let next = (st.slash_overlay.selected_index as isize + delta).rem_euclid(total as isize);
    st.slash_overlay.selected_index = next as usize;
    drop(st);
    runtime.bump_overlay_local(store);
    true
}

/// Accepts the currently selected (or indexed) `/` menu entry:
/// - Strips `/query` via single-writer `UiIntent::MutateDraft::SetText`;
/// - Attaches a [`ConfirmedSlashCommand`] chip to the active draft owner;
/// - If a local template specifies optional `harness`/`model`/`thinking`, applies them safely.
pub fn accept_slash_item(cx: &FeatureCtx, runtime: &ComposerRuntime, index: Option<usize>) -> bool {
    let (item, trigger) = {
        let st = runtime.state.borrow();
        if !st.slash_overlay.open {
            return false;
        }
        let items = st.slash_overlay.projection.selectable_items();
        let idx = index.unwrap_or(st.slash_overlay.selected_index);
        let Some(selected) = items.get(idx).cloned() else {
            return false;
        };
        (selected, st.slash_overlay.trigger.clone())
    };

    let (active_owner, current_text, is_new_thread, local_tid, remote_target) = {
        let model = cx.store.model.borrow();
        let owner = model.active_composer_draft_key();
        let text = model.draft_for(owner.as_deref()).to_owned();
        let is_new = model.active_thread_id.is_none()
            && model.active_remote_thread.is_none()
            && model.remote_new_thread_draft.is_none();
        let local_tid = model
            .active_thread()
            .filter(|_| model.active_remote_thread.is_none())
            .map(|t| t.id.clone());
        let remote_target = model.active_remote_thread.as_ref().map(|rt| {
            (
                rt.host_id.clone(),
                rt.summary.thread_id.clone(),
                Some(rt.shared_workspace_id.clone()).filter(|s| !s.trim().is_empty()),
            )
        });
        (owner, text, is_new, local_tid, remote_target)
    };
    let draft_key = active_owner.clone().unwrap_or_default();
    let target = match active_owner {
        None => DraftTarget::LocalNewThread,
        Some(owner) => DraftTarget::Thread(owner),
    };

    let stripped = strip_slash_trigger_for_chip(&current_text, trigger.as_ref());
    let confirmed = match item {
        SlashMenuItem::LocalTemplate(tpl) => {
            if let Some(h) = tpl.harness
                && is_new_thread
            {
                cx.dispatch(UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(h),
                    host_id: None,
                    shared_workspace_id: None,
                });
            }
            // P1-2 & P1-R2-1: scope model/thinking overrides strictly to `draft_key` and backfill
            // any omitted field from the thread's current effective config before dispatching
            // `UpdateThreadConfig` / `UpdateRemoteThreadConfig` so Core SQL never wipes the other column.
            if tpl.model.is_some() || tpl.thinking.is_some() {
                let (current_model, current_thinking) =
                    resolve_effective_thread_config(&cx.store, runtime, &draft_key);
                let effective_model = tpl.model.clone().or(current_model);
                let effective_thinking = Some(tpl.thinking.unwrap_or(current_thinking));
                if let Some((host_id, thread_id, shared_workspace_id)) = remote_target.clone() {
                    cx.dispatch(UiIntent::DispatchCore(Box::new(
                        UiCommand::UpdateRemoteThreadConfig {
                            host_id,
                            thread_id,
                            shared_workspace_id,
                            model_id: effective_model,
                            thinking_level: effective_thinking,
                        },
                    )));
                } else if let Some(thread_id) = local_tid.clone() {
                    cx.dispatch(UiIntent::DispatchCore(Box::new(
                        UiCommand::UpdateThreadConfig {
                            thread_id,
                            model_id: effective_model,
                            thinking_level: effective_thinking,
                        },
                    )));
                }
                let mut st = runtime.state.borrow_mut();
                if let Some(ref model_id) = tpl.model {
                    st.draft_model_overrides
                        .insert(draft_key.clone(), model_id.clone());
                }
                if let Some(thinking) = tpl.thinking {
                    st.draft_thinking_overrides
                        .insert(draft_key.clone(), thinking);
                }
            }
            ConfirmedSlashCommand {
                name: tpl.name.clone(),
                kind: ConfirmedSlashKind::LocalTemplate {
                    config_summary: tpl.config_summary(),
                    body: tpl.body,
                },
            }
        }
        SlashMenuItem::Skill(skill) => ConfirmedSlashCommand {
            name: skill.name,
            kind: ConfirmedSlashKind::Skill {
                source: skill.source,
            },
        },
        SlashMenuItem::HarnessCommand(cmd) => ConfirmedSlashCommand {
            name: cmd.name,
            kind: ConfirmedSlashKind::HarnessCommand {
                harness: cmd.harness,
            },
        },
        SlashMenuItem::AgyCommand { command, .. } => ConfirmedSlashCommand {
            name: command.name,
            kind: ConfirmedSlashKind::AgyCommand,
        },
    };

    {
        let mut st = runtime.state.borrow_mut();
        st.confirmed_slash_by_draft.insert(draft_key, confirmed);
        st.slash_overlay.open = false;
        st.slash_overlay.trigger = None;
    }

    cx.dispatch(UiIntent::MutateDraft {
        target_owner: target.into_target_owner(),
        expected_version: None,
        mutation: DraftMutation::SetText(stripped),
    });
    runtime.bump_overlay_local(&cx.store);
    runtime.bump_local();
    true
}

/// Opens the 3-field prompt template manager modal and closes the `/` popup cleanly.
pub fn open_slash_template_modal(store: &UiStore, runtime: &ComposerRuntime) {
    {
        let mut st = runtime.state.borrow_mut();
        st.slash_overlay.open = false;
        st.slash_overlay.trigger = None;
        st.open_popover = None;
        st.slash_template_modal.open = true;
        st.slash_template_modal.feedback = None;
        st.slash_template_modal.pending_delete_confirm = None;
    }
    runtime.bump_overlay_local(store);
}

/// Closes the prompt template manager modal and cancels any pending delete confirmation.
pub fn close_slash_template_modal(store: &UiStore, runtime: &ComposerRuntime) {
    let was_open = {
        let mut st = runtime.state.borrow_mut();
        let prev = st.slash_template_modal.open;
        st.slash_template_modal.open = false;
        st.slash_template_modal.pending_delete_confirm = None;
        prev
    };
    if was_open {
        runtime.bump_overlay_local(store);
    }
}

/// Validates and persists the current template form via `UiCommand::UpsertSlashTemplate`.
pub fn save_current_slash_template(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
) -> Result<(), String> {
    let (template, renamed_from) = {
        let st = runtime.state.borrow();
        let tpl = st.slash_template_modal.build_validated_template()?;
        let orig = st
            .slash_template_modal
            .editing_original_name
            .clone()
            .filter(|old| old != &tpl.name);
        (tpl, orig)
    };

    if let Some(old_name) = renamed_from {
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::DeleteSlashTemplate { name: old_name },
        )));
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::UpsertSlashTemplate {
            template: template.clone(),
        },
    )));
    {
        let mut st = runtime.state.borrow_mut();
        st.slash_template_modal.editing_original_name = Some(template.name.clone());
        st.slash_template_modal.feedback = Some((true, format!("已保存模板 /{}", template.name)));
        st.slash_template_modal.pending_delete_confirm = None;
    }
    runtime.bump_overlay_local(&cx.store);
    Ok(())
}

/// Arms `dangerous_confirm` deletion for `name` (never deleting on first click).
pub fn request_delete_slash_template(store: &UiStore, runtime: &ComposerRuntime, name: String) {
    {
        let mut st = runtime.state.borrow_mut();
        st.slash_template_modal.pending_delete_confirm = Some(name);
    }
    runtime.bump_overlay_local(store);
}

/// Confirms deletion of the armed template via `UiCommand::DeleteSlashTemplate`.
pub fn confirm_delete_slash_template(cx: &FeatureCtx, runtime: &ComposerRuntime) -> bool {
    let target = runtime
        .state
        .borrow_mut()
        .slash_template_modal
        .pending_delete_confirm
        .take();
    let Some(name) = target else {
        return false;
    };
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::DeleteSlashTemplate { name: name.clone() },
    )));
    {
        let mut st = runtime.state.borrow_mut();
        if st.slash_template_modal.editing_original_name.as_deref() == Some(name.as_str()) {
            st.slash_template_modal.reset_for_new();
        }
        st.slash_template_modal.feedback = Some((true, format!("已删除模板 /{name}")));
    }
    runtime.bump_overlay_local(&cx.store);
    true
}

/// Renders the floating `/` autocomplete popover above the composer dock (`>= 15px` UI floor).
pub fn render_slash_popover(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    viewport_height: f32,
    is_empty_centered: bool,
) -> Option<AnyElement> {
    let (open, proj, selected_idx) = {
        let st = runtime.state.borrow();
        if !st.slash_overlay.open {
            return None;
        }
        (
            st.slash_overlay.open,
            st.slash_overlay.projection.clone(),
            st.slash_overlay.selected_index,
        )
    };
    if !open {
        return None;
    }

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));
    let query = proj.query.as_str();
    let header_title = if query.is_empty() {
        match proj.active_harness {
            Some(h) => format!("{} · / 指令、Skills 与模板", h.label()),
            None => "统一 / 指令、Skills 与模板".to_owned(),
        }
    } else {
        format!("匹配 /{query}")
    };

    let mut running_idx = 0usize;
    let template_rows: Vec<(usize, SlashPromptTemplate)> = proj
        .local_templates
        .iter()
        .cloned()
        .map(|t| {
            let i = running_idx;
            running_idx += 1;
            (i, t)
        })
        .collect();
    let skill_rows: Vec<(usize, SlashSkillEntry)> = proj
        .skills
        .iter()
        .cloned()
        .map(|s| {
            let i = running_idx;
            running_idx += 1;
            (i, s)
        })
        .collect();
    let harness_rows: Vec<(usize, workbench_core::model::HarnessSlashCommand)> = proj
        .harness_commands
        .iter()
        .cloned()
        .map(|c| {
            let i = running_idx;
            running_idx += 1;
            (i, c)
        })
        .collect();
    let agy_rows: Vec<(usize, AgySlashCommand)> = proj
        .agy_commands
        .iter()
        .cloned()
        .map(|c| {
            let i = running_idx;
            running_idx += 1;
            (i, c)
        })
        .collect();
    let folded_rows: Vec<(usize, AgySlashCommand)> = if proj.folded_visible {
        proj.folded_commands
            .iter()
            .cloned()
            .map(|c| {
                let i = running_idx;
                running_idx += 1;
                (i, c)
            })
            .collect()
    } else {
        Vec::new()
    };

    let folded_count = proj.folded_commands.len();
    let store_mgr = Rc::clone(&cx.store);
    let rt_mgr = Rc::clone(runtime);
    let store_fold = Rc::clone(&cx.store);
    let rt_fold = Rc::clone(runtime);
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let mut list_col = view().p(px(6.)).flex().flex_col().gap(px(4.));

    if !template_rows.is_empty() {
        list_col = list_col.child(render_section_title(
            theme,
            "本地模板（3 字段头）",
            None,
            false,
        ));
        for (idx, tpl) in template_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            let cmd_label = tpl.display_command();
            let summary = tpl.config_summary();
            let desc = if !tpl.description.is_empty() {
                tpl.description.clone()
            } else {
                tpl.body.lines().next().unwrap_or("").trim().to_owned()
            };
            list_col = list_col.child(
                view()
                    .test_id(&format!("slash-tpl-row-{idx}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(if is_sel {
                        active_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = accept_slash_item(&cx_click, &rt_click, Some(idx));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                view()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        text(SharedString::from(cmd_label))
                                            .font_family(theme.fonts.mono_stack.clone())
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.text),
                                    )
                                    .when_some(summary, |row, cfg| {
                                        row.child(
                                            text(SharedString::from(cfg))
                                                .text_size(code_font)
                                                .text_color(theme.text_muted),
                                        )
                                    }),
                            )
                            .when(!desc.is_empty(), |c| {
                                c.child(
                                    text(SharedString::from(desc))
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint)
                                        .truncate(),
                                )
                            }),
                    )
                    .child(
                        text("模板")
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .flex_shrink_0(),
                    ),
            );
        }
    }

    if !skill_rows.is_empty() {
        let badge = format!("{} 项", skill_rows.len());
        list_col = list_col.child(render_section_title(
            theme,
            "已安装 Skills",
            Some(badge.as_str()),
            false,
        ));
        for (idx, skill) in skill_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            let cmd_label = skill.display_command();
            let badge_label = skill.source.badge_label();
            let desc = skill.description.clone();
            list_col = list_col.child(
                view()
                    .test_id(&format!("slash-skill-row-{idx}"))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(if is_sel {
                        active_bg
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = accept_slash_item(&cx_click, &rt_click, Some(idx));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                text(SharedString::from(cmd_label))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                            )
                            .when(!desc.is_empty(), |c| {
                                c.child(
                                    text(SharedString::from(desc))
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint)
                                        .truncate(),
                                )
                            }),
                    )
                    .child(
                        text(badge_label)
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .flex_shrink_0(),
                    ),
            );
        }
    }

    if !harness_rows.is_empty() {
        list_col = list_col.child(render_section_title(theme, "内置指令", None, false));
        for (idx, cmd) in harness_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            list_col = list_col.child(render_simple_slash_row(
                theme,
                &format!("slash-harness-row-{idx}"),
                cmd.display_command(),
                cmd.description,
                "内置",
                is_sel,
                move || {
                    let _ = accept_slash_item(&cx_click, &rt_click, Some(idx));
                },
            ));
        }
    }

    if !agy_rows.is_empty() {
        let live = proj.agy_source == AgyCommandsSource::LiveSession;
        list_col = list_col.child(render_section_title(
            theme,
            "agy 原生指令",
            Some(proj.agy_source.badge_label()),
            live,
        ));
        for (idx, cmd) in agy_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            list_col = list_col.child(render_simple_slash_row(
                theme,
                &format!("slash-agy-row-{idx}"),
                cmd.display_command(),
                cmd.description,
                "agy",
                is_sel,
                move || {
                    let _ = accept_slash_item(&cx_click, &rt_click, Some(idx));
                },
            ));
        }
    }

    if folded_count > 0 {
        let label = if proj.folded_visible {
            format!("收起高消耗/冲突指令（{folded_count}）")
        } else {
            format!("展开高消耗/冲突指令（{folded_count}）")
        };
        list_col = list_col.child(
            view()
                .test_id("slash-folded-toggle")
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    let mut st = rt_fold.state.borrow_mut();
                    st.slash_overlay.folded_manually_expanded =
                        !st.slash_overlay.folded_manually_expanded;
                    let expanded = st.slash_overlay.folded_manually_expanded;
                    let q = st.slash_overlay.projection.query.clone();
                    let h = st.slash_overlay.projection.active_harness;
                    let skills = st.slash_overlay.installed_skills.clone();
                    let scanning = st.slash_overlay.is_scanning_skills;
                    drop(st);
                    let templates = store_fold.model.borrow().slash_templates.clone();
                    let (agy_cmds, agy_src) = resolve_agy_commands(&store_fold);
                    let h_cmds = h
                        .map(builtin_slash_commands_for_harness)
                        .unwrap_or_default();
                    let next_proj = SlashMenuProjection::build_unified(
                        &q, h, &templates, &skills, &h_cmds, &agy_cmds, agy_src, scanning, expanded,
                    );
                    rt_fold.state.borrow_mut().slash_overlay.projection = next_proj;
                    rt_fold.bump_overlay_local(&store_fold);
                })
                .child(
                    text(SharedString::from(label))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );
        for (idx, cmd) in folded_rows {
            let is_sel = idx == selected_idx;
            let cx_click = cx.clone();
            let rt_click = Rc::clone(runtime);
            list_col = list_col.child(render_simple_slash_row(
                theme,
                &format!("slash-folded-row-{idx}"),
                cmd.display_command(),
                cmd.description,
                "高消耗",
                is_sel,
                move || {
                    let _ = accept_slash_item(&cx_click, &rt_click, Some(idx));
                },
            ));
        }
    }

    if proj.is_empty() && !proj.is_scanning_skills {
        list_col = list_col.child(
            view().px(px(10.)).py(px(12.)).child(
                text("未找到匹配的斜杠指令或模板 · Esc 关闭")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    }

    Some(
        view()
            .test_id("composer-slash-popover")
            .w_full()
            .mb(px(8.))
            .rounded(theme.r_shell)
            .bg(theme.floating)
            .border_1()
            .border_color(theme.line_strong)
            .shadow(theme.sh_floating.clone())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                view()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                text(SharedString::from(header_title))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                            )
                            .child(
                                text("↑↓ 选择 · Enter/Tab 确认 · Esc 关闭")
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint),
                            ),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id("btn-open-slash-template-manager")
                            .px(px(10.))
                            .h(px(30.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || open_slash_template_modal(&store_mgr, &rt_mgr))
                            .flex()
                            .items_center()
                            .child(
                                text("管理模板")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            ),
                        theme,
                    )),
            )
            .child(
                scroll()
                    .max_h(px(clamp_composer_popover_list_max_height(
                        300.0,
                        viewport_height,
                        is_empty_centered,
                    )))
                    .w_full()
                    .child(list_col),
            )
            .into_element(),
    )
}

/// Renders the 3-field prompt template manager modal (`harness`, `model`, `thinking`) with
/// explicit `dangerous_confirm` deletion guard (`>= 15px` UI floor).
pub fn render_slash_template_modal(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> Option<AnyElement> {
    let modal = runtime.state.borrow().slash_template_modal.clone();
    if !modal.open {
        return None;
    }
    let templates = cx.store.model.borrow().slash_templates.clone();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let store_close = Rc::clone(&cx.store);
    let rt_close = Rc::clone(runtime);
    let store_close_btn = Rc::clone(&cx.store);
    let rt_close_btn = Rc::clone(runtime);
    let store_new = Rc::clone(&cx.store);
    let rt_new = Rc::clone(runtime);
    let cx_save = cx.clone();
    let rt_save = Rc::clone(runtime);

    let rt_name = Rc::clone(runtime);
    let rt_desc = Rc::clone(runtime);
    let rt_model = Rc::clone(runtime);
    let rt_body = Rc::clone(runtime);

    let mut tpl_list = view().flex().flex_col().gap(px(4.));
    if templates.is_empty() {
        tpl_list = tpl_list.child(
            text("暂无自定义模板，点击右上角「新建」创建")
                .text_size(ui_font)
                .text_color(theme.text_muted),
        );
    } else {
        for tpl in &templates {
            let is_editing = modal.editing_original_name.as_deref() == Some(tpl.name.as_str());
            let tpl_edit = tpl.clone();
            let store_edit = Rc::clone(&cx.store);
            let rt_edit = Rc::clone(runtime);
            let tpl_del_name = tpl.name.clone();
            let store_del = Rc::clone(&cx.store);
            let rt_del = Rc::clone(runtime);
            let danger_sig = theme.signal(SignalPriority::Error);

            tpl_list = tpl_list.child(
                view()
                    .test_id(&format!("slash-modal-item-{}", tpl.name))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(if is_editing { active_bg } else { theme.inset })
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .cursor_pointer()
                            .on_press(move || {
                                rt_edit
                                    .state
                                    .borrow_mut()
                                    .slash_template_modal
                                    .load_template(&tpl_edit);
                                rt_edit.bump_overlay_local(&store_edit);
                            })
                            .child(
                                text(SharedString::from(tpl.display_command()))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .truncate(),
                            ),
                    )
                    .child(
                        view()
                            .test_id(&format!("slash-modal-del-{}", tpl.name))
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .h(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(8.))
                            .rounded(theme.r_control)
                            .bg(danger_sig.bg)
                            .border_1()
                            .border_color(danger_sig.border)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_press(move || {
                                request_delete_slash_template(
                                    &store_del,
                                    &rt_del,
                                    tpl_del_name.clone(),
                                );
                            })
                            .child(text("删除").text_size(ui_font).text_color(danger_sig.ink)),
                    ),
            );
        }
    }

    // Harness selector pills (optional 1/3 header)
    let mut harness_row = view().flex().flex_row().flex_wrap().gap(px(6.));
    for (opt, label) in [
        (None, "不指定"),
        (Some(HarnessKind::Codex), "Codex"),
        (Some(HarnessKind::Pi), "Pi"),
        (Some(HarnessKind::Agy), "agy"),
    ] {
        let selected = modal.selected_harness == opt;
        let store_h = Rc::clone(&cx.store);
        let rt_h = Rc::clone(runtime);
        harness_row = harness_row.child(
            view()
                .px(px(10.))
                .h(px(30.))
                .rounded(theme.r_control)
                .bg(if selected { theme.brand } else { theme.inset })
                .border_1()
                .border_color(if selected { theme.brand } else { theme.line })
                .cursor_pointer()
                .flex()
                .items_center()
                .on_press(move || {
                    rt_h.state
                        .borrow_mut()
                        .slash_template_modal
                        .selected_harness = opt;
                    rt_h.bump_overlay_local(&store_h);
                })
                .child(text(label).text_size(ui_font).text_color(if selected {
                    theme.brand_fg
                } else {
                    theme.text
                })),
        );
    }

    // Thinking selector pills (optional 3/3 header)
    let mut thinking_row = view().flex().flex_row().flex_wrap().gap(px(6.));
    for opt in std::iter::once(None).chain(ThinkingLevel::ALL.iter().copied().map(Some)) {
        let selected = modal.selected_thinking == opt;
        let label = opt.map_or("不指定", ThinkingLevel::label);
        let store_t = Rc::clone(&cx.store);
        let rt_t = Rc::clone(runtime);
        thinking_row = thinking_row.child(
            view()
                .px(px(8.))
                .h(px(30.))
                .rounded(theme.r_control)
                .bg(if selected { theme.brand } else { theme.inset })
                .border_1()
                .border_color(if selected { theme.brand } else { theme.line })
                .cursor_pointer()
                .flex()
                .items_center()
                .on_press(move || {
                    rt_t.state
                        .borrow_mut()
                        .slash_template_modal
                        .selected_thinking = opt;
                    rt_t.bump_overlay_local(&store_t);
                })
                .child(text(label).text_size(ui_font).text_color(if selected {
                    theme.brand_fg
                } else {
                    theme.text
                })),
        );
    }

    let danger_confirm_bar = modal.pending_delete_confirm.as_ref().map(|pending_name| {
        let cx_yes = cx.clone();
        let rt_yes = Rc::clone(runtime);
        let store_no = Rc::clone(&cx.store);
        let rt_no = Rc::clone(runtime);
        let sig = theme.signal(SignalPriority::Error);
        view()
            .test_id("slash-template-dangerous-confirm")
            .p(px(10.))
            .rounded(theme.r_control)
            .bg(sig.bg)
            .border_1()
            .border_color(sig.border)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                text(SharedString::from(format!(
                    "确认删除模板 /{pending_name}？此操作不可撤销"
                )))
                .text_size(ui_font)
                .text_color(sig.ink),
            )
            .child(
                view()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(
                        view()
                            .test_id("slash-template-confirm-cancel")
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .h(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                rt_no
                                    .state
                                    .borrow_mut()
                                    .slash_template_modal
                                    .pending_delete_confirm = None;
                                rt_no.bump_overlay_local(&store_no);
                            })
                            .child(text("取消").text_size(ui_font).text_color(theme.text)),
                    )
                    .child(
                        view()
                            .test_id("slash-template-confirm-delete")
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .h(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.bad)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                let _ = confirm_delete_slash_template(&cx_yes, &rt_yes);
                            })
                            .child(
                                text("确认删除")
                                    .text_size(ui_font)
                                    .text_color(theme.brand_fg),
                            ),
                    ),
            )
    });

    Some(
        view()
            .test_id("composer-slash-template-modal-layer")
            .w_full()
            .mb(px(8.))
            .rounded(theme.r_shell)
            .bg(theme.floating)
            .border_1()
            .border_color(theme.line_strong)
            .shadow(theme.sh_overlay.clone())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                view()
                    .px(px(14.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        text("提示词模板管理器（3 字段头：harness / model / thinking）")
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .child(
                                view()
                                    .test_id("slash-modal-new-btn")
                                    .px(px(10.))
                                    .h(px(30.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        rt_new
                                            .state
                                            .borrow_mut()
                                            .slash_template_modal
                                            .reset_for_new();
                                        rt_new.bump_overlay_local(&store_new);
                                    })
                                    .child(text("新建").text_size(ui_font).text_color(theme.text)),
                            )
                            .child(
                                view()
                                    .test_id("slash-modal-close-btn")
                                    .px(px(10.))
                                    .h(px(30.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        close_slash_template_modal(&store_close_btn, &rt_close_btn);
                                    })
                                    .child(text("关闭").text_size(ui_font).text_color(theme.text)),
                            ),
                    ),
            )
            .child(
                scroll().max_h(px(420.)).w_full().child(
                    view()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .when_some(danger_confirm_bar, |col, bar| col.child(bar))
                        .child(tpl_list)
                        .child(
                            view()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    text("命令名（不含 /）")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    input()
                                        .test_id("slash-modal-name-input")
                                        .value(modal.name_value.clone())
                                        .placeholder("例如 review")
                                        .text_size(ui_font)
                                        .text_color(theme.text)
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .on_change(move |v: &str| {
                                            rt_name
                                                .state
                                                .borrow_mut()
                                                .slash_template_modal
                                                .name_value = v.to_owned();
                                        }),
                                )
                                .child(
                                    text("简介（可选）")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    input()
                                        .test_id("slash-modal-desc-input")
                                        .value(modal.description_value.clone())
                                        .placeholder("简短说明用途")
                                        .text_size(ui_font)
                                        .text_color(theme.text)
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .on_change(move |v: &str| {
                                            rt_desc
                                                .state
                                                .borrow_mut()
                                                .slash_template_modal
                                                .description_value = v.to_owned();
                                        }),
                                )
                                .child(
                                    text("1/3 引擎 (harness)")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(harness_row)
                                .child(
                                    text("2/3 模型 ID (model，可选)")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    input()
                                        .test_id("slash-modal-model-input")
                                        .value(modal.model_value.clone())
                                        .placeholder("例如 gpt-5.3-codex")
                                        .text_size(ui_font)
                                        .text_color(theme.text)
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .on_change(move |v: &str| {
                                            rt_model
                                                .state
                                                .borrow_mut()
                                                .slash_template_modal
                                                .model_value = v.to_owned();
                                        }),
                                )
                                .child(
                                    text("3/3 思考深度 (thinking)")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(thinking_row)
                                .child(
                                    text("模板提示词正文")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    input()
                                        .test_id("slash-modal-body-input")
                                        .multiline(true)
                                        .value(modal.body_value.clone())
                                        .placeholder("输入模板正文…")
                                        .text_size(ui_font)
                                        .text_color(theme.text)
                                        .min_h(px(88.))
                                        .px(px(10.))
                                        .py(px(8.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .on_change(move |v: &str| {
                                            rt_body
                                                .state
                                                .borrow_mut()
                                                .slash_template_modal
                                                .body_value = v.to_owned();
                                        }),
                                ),
                        )
                        .when_some(modal.feedback.clone(), |col, (ok, msg)| {
                            let color = if ok { theme.good_ink } else { theme.bad_ink };
                            col.child(
                                text(SharedString::from(msg))
                                    .text_size(ui_font)
                                    .text_color(color),
                            )
                        })
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    view()
                                        .px(px(12.))
                                        .h(px(32.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            close_slash_template_modal(&store_close, &rt_close);
                                        })
                                        .child(
                                            text("取消").text_size(ui_font).text_color(theme.text),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id("slash-modal-save-btn")
                                        .px(px(14.))
                                        .h(px(32.))
                                        .rounded(theme.r_control)
                                        .bg(theme.brand)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            if let Err(err) =
                                                save_current_slash_template(&cx_save, &rt_save)
                                            {
                                                rt_save
                                                    .state
                                                    .borrow_mut()
                                                    .slash_template_modal
                                                    .feedback = Some((false, err));
                                                rt_save.bump_overlay_local(&cx_save.store);
                                            }
                                        })
                                        .child(
                                            text("保存模板")
                                                .text_size(ui_font)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.brand_fg),
                                        ),
                                ),
                        ),
                ),
            )
            .into_element(),
    )
}

fn render_section_title(
    theme: &NshTheme,
    title: &str,
    badge: Option<&str>,
    highlight: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let sig = theme.signal(SignalPriority::Running);
    view()
        .px(px(8.))
        .pt(px(4.))
        .pb(px(2.))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            text(SharedString::from(title.to_owned()))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_muted),
        )
        .when_some(badge, |row, label| {
            row.child(
                view()
                    .px(px(6.))
                    .h(px(24.))
                    .rounded(theme.r_chip)
                    .bg(if highlight { sig.bg } else { theme.inset })
                    .border_1()
                    .border_color(if highlight { sig.border } else { theme.line })
                    .flex()
                    .items_center()
                    .child(
                        text(SharedString::from(label.to_owned()))
                            .text_size(ui_font)
                            .text_color(if highlight { sig.ink } else { theme.text_faint }),
                    ),
            )
        })
        .into_element()
}

fn render_simple_slash_row(
    theme: &NshTheme,
    test_id: &str,
    command: String,
    description: String,
    badge: &'static str,
    is_selected: bool,
    on_press: impl Fn() + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    view()
        .test_id(test_id)
        .px(px(10.))
        .py(px(6.))
        .rounded(theme.r_control)
        .cursor_pointer()
        .bg(if is_selected {
            active_bg
        } else {
            Hsla::transparent_black()
        })
        .hover(move |s| s.bg(hover_bg))
        .on_press(on_press)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    text(SharedString::from(command))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .when(!description.is_empty(), |c| {
                    c.child(
                        text(SharedString::from(description))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    )
                }),
        )
        .child(
            text(badge)
                .text_size(ui_font)
                .text_color(theme.text_faint)
                .flex_shrink_0(),
        )
        .into_element()
}
