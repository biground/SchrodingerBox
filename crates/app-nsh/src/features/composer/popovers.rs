//! Five mutually exclusive composer popovers (`Plus`, `Harness`, `Model`, `Thinking`, `Permission`)
//! plus `Usage` mutual exclusion, viewport clamping, and outside-click dismissal (`WO-208`, `WO-016`).

use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    AgyModeOption, CODEX_MODE_AUTO, HarnessKind, ThinkingLevel, agy_mode_label,
    codex_permission_catalog, format_compact_tokens, is_codex_full_access_mode,
    normalize_codex_permission_mode,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{DraftMutation, DraftTarget, FeatureCtx, UiIntent, UiPreferencePatch};
use crate::store::{DirtyFlags, ScopedNewCodexPermission, UiStore, select_composer_agy_mode};
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, TOAST_DEFAULT_DURATION, ToastTone};

use super::slash::open_slash_template_modal;
use super::state::{ComposerRuntime, PendingDangerousPermission};
use super::usage_bar::UsagePopoverKind;

/// Anti-reopen debounce window after closing a popover via outside click.
const POPOVER_REOPEN_DEBOUNCE: Duration = Duration::from_millis(80);

/// Mutually exclusive floating popovers anchored above the composer dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerPopoverKind {
    Plus,
    Harness,
    Model,
    Thinking,
    Permission,
    Usage(UsagePopoverKind),
}

/// Pure horizontal width & offset clamping preventing narrow-pane overflow (`WO-016`).
pub fn clamp_composer_popover_horizontal(
    preferred_left: f32,
    preferred_width: f32,
    max_width: f32,
    host_width: f32,
) -> (f32, f32) {
    let safe_host = if host_width.is_finite() && host_width > 0.0 {
        host_width
    } else {
        760.0
    };
    let clamped_width = preferred_width.min(max_width).min(safe_host).max(200.0);
    let max_left = (safe_host - clamped_width).max(0.0);
    let clamped_left = preferred_left.clamp(0.0, max_left);
    (clamped_left, clamped_width)
}

/// Pure vertical scrollable list height clamping keeping popovers within viewport height (`WO-016`).
pub fn clamp_composer_popover_list_max_height(
    preferred_max_h: f32,
    viewport_height: f32,
    is_empty_centered: bool,
) -> f32 {
    let vh = if viewport_height.is_finite() && viewport_height > 0.0 {
        viewport_height
    } else {
        900.0
    };
    let available = if is_empty_centered {
        (vh * 0.45 - 64.0).max(160.0)
    } else {
        (vh - 240.0).max(180.0)
    };
    preferred_max_h.min(available)
}

/// Toggles `target` popover with strict mutual exclusion and anti-reopen guard.
///
/// P0-01: strictly refuses to open `ComposerPopoverKind::Permission` for remote threads or
/// remote new-thread drafts.
pub fn toggle_composer_popover(
    store: &UiStore,
    runtime: &ComposerRuntime,
    target: ComposerPopoverKind,
) -> Option<ComposerPopoverKind> {
    if target == ComposerPopoverKind::Permission {
        let is_remote = {
            let model = store.model.borrow();
            model.active_remote_thread.is_some() || model.remote_new_thread_draft.is_some()
        };
        if is_remote {
            let mut st = runtime.state.borrow_mut();
            if st.open_popover == Some(ComposerPopoverKind::Permission) {
                st.open_popover = None;
            }
            drop(st);
            runtime.bump_overlay_local(store);
            return None;
        }
    }
    let now = Instant::now();
    let next = {
        let mut st = runtime.state.borrow_mut();
        if st.open_popover == Some(target) {
            st.open_popover = None;
            st.last_popover_close_at = Some((target, now));
            None
        } else if st.last_popover_close_at.is_some_and(|(kind, closed_at)| {
            kind == target && now.saturating_duration_since(closed_at) < POPOVER_REOPEN_DEBOUNCE
        }) {
            st.open_popover = None;
            None
        } else {
            st.open_popover = Some(target);
            // Close slash / mention menus when a toolbar popover opens.
            st.slash_overlay.open = false;
            st.mention_overlay.open = false;
            Some(target)
        }
    };
    runtime.bump_overlay_local(store);
    next
}

/// Explicitly opens `target` popover (for command palette / custom intents) without toggling off
/// or hitting the outside-click reopen debounce (`P1-12`).
///
/// P0-01: strictly refuses to open `ComposerPopoverKind::Permission` for remote threads or
/// remote new-thread drafts.
pub fn open_composer_popover(
    store: &UiStore,
    runtime: &ComposerRuntime,
    target: ComposerPopoverKind,
) -> Option<ComposerPopoverKind> {
    if target == ComposerPopoverKind::Permission {
        let is_remote = {
            let model = store.model.borrow();
            model.active_remote_thread.is_some() || model.remote_new_thread_draft.is_some()
        };
        if is_remote {
            let mut st = runtime.state.borrow_mut();
            if st.open_popover == Some(ComposerPopoverKind::Permission) {
                st.open_popover = None;
            }
            drop(st);
            runtime.bump_overlay_local(store);
            return None;
        }
    }
    {
        let mut st = runtime.state.borrow_mut();
        st.open_popover = Some(target);
        st.last_popover_close_at = None;
        st.slash_overlay.open = false;
        st.mention_overlay.open = false;
    }
    runtime.bump_overlay_local(store);
    runtime.bump_local();
    Some(target)
}

/// Closes any currently open composer popover (used by outside-click scrim and `Esc`).
pub fn close_composer_popover(store: &UiStore, runtime: &ComposerRuntime) -> bool {
    let closed = {
        let mut st = runtime.state.borrow_mut();
        if let Some(prev) = st.open_popover.take() {
            st.last_popover_close_at = Some((prev, Instant::now()));
            true
        } else {
            false
        }
    };
    if closed {
        runtime.bump_overlay_local(store);
    }
    closed
}

/// Renders the currently open toolbar popover (`Plus`, `Harness`, `Model`, `Thinking`, `Permission`)
/// with an outside-click dismissible backdrop and bounded scrollable list (`>= 15px` UI floor).
pub fn render_active_toolbar_popover(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    host_width: f32,
    viewport_height: f32,
    is_empty_centered: bool,
) -> Option<AnyElement> {
    let open_kind = runtime.state.borrow().open_popover?;
    if matches!(open_kind, ComposerPopoverKind::Usage(_)) {
        return None;
    }

    let (pref_w, max_w, pref_h) = match open_kind {
        ComposerPopoverKind::Plus => (280.0, 320.0, 320.0),
        ComposerPopoverKind::Harness => (264.0, 320.0, 300.0),
        ComposerPopoverKind::Model => (380.0, 420.0, 320.0),
        ComposerPopoverKind::Thinking => (236.0, 280.0, 300.0),
        ComposerPopoverKind::Permission => (400.0, 420.0, 360.0),
        ComposerPopoverKind::Usage(_) => return None,
    };
    let (_, width) = clamp_composer_popover_horizontal(0.0, pref_w, max_w, host_width);
    let list_max_h =
        clamp_composer_popover_list_max_height(pref_h, viewport_height, is_empty_centered);

    let body = match open_kind {
        ComposerPopoverKind::Plus => render_plus_popover_body(cx, runtime, theme),
        ComposerPopoverKind::Harness => render_harness_popover_body(cx, runtime, theme),
        ComposerPopoverKind::Model => render_model_popover_body(cx, runtime, theme),
        ComposerPopoverKind::Thinking => render_thinking_popover_body(cx, runtime, theme),
        ComposerPopoverKind::Permission => render_permission_popover_body(cx, runtime, theme),
        ComposerPopoverKind::Usage(_) => return None,
    };

    let store_close = Rc::clone(&cx.store);
    let rt_close = Rc::clone(runtime);

    Some(
        view()
            .test_id("composer-popover-wrapper")
            .w_full()
            .mb(px(8.))
            .flex()
            .flex_row()
            .justify_between()
            .items_end()
            .child(
                view()
                    .test_id("composer-active-popover")
                    .w(px(width))
                    .rounded(theme.r_shell)
                    .bg(theme.floating)
                    .border_1()
                    .border_color(theme.line_strong)
                    .shadow(theme.sh_floating.clone())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(scroll().max_h(px(list_max_h)).w_full().child(body)),
            )
            .child(
                view()
                    .test_id("composer-popover-outside-dismiss")
                    .flex_1()
                    .h(px(36.))
                    .cursor_pointer()
                    .on_press(move || {
                        let _ = close_composer_popover(&store_close, &rt_close);
                    }),
            )
            .into_element(),
    )
}

/// Returns the current local Codex new-thread draft scope `(workspace_id, draft_key,
/// local_new_draft_generation)` (`WO-209b`, `P0-01`).
///
/// Strictly returns `None` for remote threads, remote new-thread drafts, existing local threads,
/// and non-Codex harnesses.
pub fn current_local_codex_new_draft_scope(store: &UiStore) -> Option<(String, String, u64)> {
    let (workspace_id, draft_key) = {
        let model = store.model.borrow();
        if model.active_remote_thread.is_some()
            || model.remote_new_thread_draft.is_some()
            || model.active_thread_id.is_some()
            || model.active_harness() != HarnessKind::Codex
        {
            return None;
        }
        (
            model.active_workspace_id.clone(),
            model.active_composer_draft_key().unwrap_or_default(),
        )
    };
    Some((workspace_id, draft_key, store.local_new_draft_generation()))
}

/// Returns the staged local Codex new-thread permission mode ONLY when it matches the exact
/// active `(workspace_id, draft_key, local_new_draft_generation)` (`WO-209b`, `P0-01`).
pub fn active_staged_local_codex_permission_mode(store: &UiStore) -> Option<String> {
    let (workspace_id, draft_key, generation) = current_local_codex_new_draft_scope(store)?;
    store
        .transient
        .borrow()
        .staged_local_codex_permission
        .as_ref()
        .filter(|perm| {
            perm.workspace_id == workspace_id
                && perm.draft_key == draft_key
                && perm.draft_generation == generation
        })
        .map(|perm| perm.mode_id.clone())
}

/// Validates that a pending dangerous permission confirmation still targets the exact same
/// local thread or local new-thread `(workspace_id, draft_key, draft_generation)` and harness
/// (`WO-209b`, `P0-01`).
pub fn is_pending_dangerous_permission_valid(
    store: &UiStore,
    pending: &PendingDangerousPermission,
) -> bool {
    if store.local_new_draft_generation() != pending.draft_generation {
        return false;
    }
    let model = store.model.borrow();
    if model.active_remote_thread.is_some() || model.remote_new_thread_draft.is_some() {
        return false;
    }
    if model.active_harness() != pending.harness {
        return false;
    }
    let current_draft_key = model.active_composer_draft_key().unwrap_or_default();
    if current_draft_key != pending.draft_key {
        return false;
    }
    match pending.thread_id.as_deref() {
        Some(expected_tid) => {
            model.active_thread_id.as_deref() == Some(expected_tid)
                && model
                    .active_thread()
                    .is_some_and(|t| t.workspace_id == pending.workspace_id)
        }
        None => {
            model.active_thread_id.is_none()
                && pending.harness == HarnessKind::Codex
                && model.active_workspace_id == pending.workspace_id
        }
    }
}

/// Renders the optional dangerous-permission confirmation modal (`--dangerously-skip-permissions`
/// or Codex Full Access), automatically discarding stale confirmations whose target changed.
pub fn render_dangerous_permission_confirm(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> Option<AnyElement> {
    let pending = runtime
        .state
        .borrow()
        .pending_dangerous_permission
        .clone()?;
    if !is_pending_dangerous_permission_valid(&cx.store, &pending) {
        runtime.state.borrow_mut().pending_dangerous_permission = None;
        runtime.bump_overlay_local(&cx.store);
        return None;
    }
    let mode_id = pending.mode_id;
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let sig = theme.signal(SignalPriority::Error);

    let store_cancel = Rc::clone(&cx.store);
    let rt_cancel = Rc::clone(runtime);
    let cx_confirm = cx.clone();
    let rt_confirm = Rc::clone(runtime);

    Some(
        view()
            .test_id("composer-dangerous-permission-confirm")
            .w_full()
            .mb(px(8.))
            .p(px(12.))
            .rounded(theme.r_shell)
            .bg(sig.bg)
            .border_1()
            .border_color(sig.border)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                text(SharedString::from(format!(
                    "确认切换到高危权限模式「{}」？该模式将跳过审批直接执行命令",
                    agy_mode_label(&mode_id)
                )))
                .text_size(ui_font)
                .text_color(sig.ink)
                .flex_1(),
            )
            .child(
                view()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(
                        view()
                            .test_id("btn-dangerous-perm-cancel")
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
                                rt_cancel.state.borrow_mut().pending_dangerous_permission = None;
                                rt_cancel.bump_overlay_local(&store_cancel);
                            })
                            .child(text("取消").text_size(ui_font).text_color(theme.text)),
                    )
                    .child(
                        view()
                            .test_id("btn-dangerous-perm-confirm")
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .h(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.bad)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                let _ =
                                    confirm_pending_dangerous_permission(&cx_confirm, &rt_confirm);
                            })
                            .child(
                                text("确认启用")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.brand_fg),
                            ),
                    ),
            )
            .into_element(),
    )
}

fn render_plus_popover_body(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let store_tpl = Rc::clone(&cx.store);
    let rt_tpl = Rc::clone(runtime);

    let cx_slash = cx.clone();
    let rt_slash = Rc::clone(runtime);
    let cx_mention = cx.clone();
    let rt_mention = Rc::clone(runtime);
    let cx_refresh = cx.clone();
    let rt_refresh = Rc::clone(runtime);

    let active_harness = cx.store.model.borrow().active_harness();

    view()
        .test_id("composer-popover-plus")
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(popover_header(theme, "更多插入与快捷工具"))
        .child(popover_row(
            theme,
            "plus-insert-slash",
            "插入 / 斜杠指令或模板",
            "列出 Skills、指令与 3 字段模板",
            false,
            hover_bg,
            move || {
                let _ = close_composer_popover(&cx_slash.store, &rt_slash);
                let (owner, cur) = {
                    let m = cx_slash.store.model.borrow();
                    let o = m.active_composer_draft_key();
                    let t = m.draft_for(o.as_deref()).to_owned();
                    (o, t)
                };
                let next = if cur.is_empty() || cur.ends_with(char::is_whitespace) {
                    format!("{cur}/")
                } else {
                    format!("{cur} /")
                };
                let cursor_u16 = next.encode_utf16().count() as u32;
                let target = match owner {
                    None => DraftTarget::LocalNewThread,
                    Some(o) => DraftTarget::Thread(o),
                };
                cx_slash.dispatch(UiIntent::MutateDraft {
                    target_owner: target.into_target_owner(),
                    expected_version: None,
                    mutation: DraftMutation::SetText(next.clone()),
                });
                super::slash::update_slash_trigger_from_draft(
                    &cx_slash.store,
                    &rt_slash,
                    &next,
                    cursor_u16,
                );
            },
        ))
        .child(popover_row(
            theme,
            "plus-insert-mention",
            "插入 @ 文件或会话引用",
            "按需引用相对路径、历史会话或固定消息",
            false,
            hover_bg,
            move || {
                let _ = close_composer_popover(&cx_mention.store, &rt_mention);
                let (owner, cur) = {
                    let m = cx_mention.store.model.borrow();
                    let o = m.active_composer_draft_key();
                    let t = m.draft_for(o.as_deref()).to_owned();
                    (o, t)
                };
                let next = if cur.is_empty() || cur.ends_with(char::is_whitespace) {
                    format!("{cur}@")
                } else {
                    format!("{cur} @")
                };
                let cursor_u16 = next.encode_utf16().count() as u32;
                let target = match owner {
                    None => DraftTarget::LocalNewThread,
                    Some(o) => DraftTarget::Thread(o),
                };
                cx_mention.dispatch(UiIntent::MutateDraft {
                    target_owner: target.into_target_owner(),
                    expected_version: None,
                    mutation: DraftMutation::SetText(next.clone()),
                });
                super::mention::update_mention_trigger_from_draft(
                    &cx_mention.store,
                    &rt_mention,
                    &next,
                    cursor_u16,
                );
            },
        ))
        .child(popover_row(
            theme,
            "plus-manage-templates",
            "管理提示词模板…",
            "新建 / 编辑 / 删除 3 字段模板",
            false,
            hover_bg,
            move || {
                open_slash_template_modal(&store_tpl, &rt_tpl);
            },
        ))
        .child(popover_row(
            theme,
            "plus-refresh-models",
            &format!("刷新 {} 模型目录", active_harness.label()),
            "拉取最新可用模型列表",
            false,
            hover_bg,
            move || {
                let _ = close_composer_popover(&cx_refresh.store, &rt_refresh);
                cx_refresh.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::RefreshModels {
                    harness: active_harness,
                })));
            },
        ))
        .child(
            view().px(px(8.)).py(px(4.)).child(
                text("提示：可直接拖入图片/文件/侧栏会话，或 Ctrl+V 粘贴截图")
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            ),
        )
        .into_element()
}

/// Handles selecting a harness from the composer harness popover (`WO-209b`, `P1-01`).
///
/// - Existing local or remote threads are locked and reject harness switching.
/// - Remote new-thread drafts preserve `(host_id, shared_workspace_id)` and draft text:
///   - Re-selecting the current harness simply closes the popover (zero `NewThread` intent).
///   - Selecting another harness validates `model.remote_capabilities_for(&host_id, Some(&sw_id))`;
///     if capabilities are missing or disallow `target`, blocks explicitly with a Warning Toast
///     (zero `NewThread`, zero local fallback).
///   - If supported, dispatches `UiIntent::NewThread` preserving `(host_id, shared_workspace_id)`.
/// - Local new-thread drafts switch locally (re-selecting current harness is a no-op close).
pub fn select_composer_harness(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    target: HarnessKind,
) -> bool {
    let _ = close_composer_popover(&cx.store, runtime);

    enum HarnessSelectionPlan {
        Locked,
        Noop,
        RemoteUnsupported {
            target: HarnessKind,
        },
        RemoteSwitch {
            host_id: String,
            shared_workspace_id: String,
            draft_key: String,
        },
        LocalSwitch {
            draft_key: String,
        },
    }

    let plan = {
        let model = cx.store.model.borrow();
        if model.active_thread_id.is_some() || model.active_remote_thread.is_some() {
            HarnessSelectionPlan::Locked
        } else if let Some(ref remote_draft) = model.remote_new_thread_draft {
            if remote_draft.harness == target {
                HarnessSelectionPlan::Noop
            } else {
                let supported = model
                    .remote_capabilities_for(
                        &remote_draft.host_id,
                        Some(remote_draft.shared_workspace_id.as_str()),
                    )
                    .is_some_and(|caps| caps.harnesses.contains(&target));
                if supported {
                    HarnessSelectionPlan::RemoteSwitch {
                        host_id: remote_draft.host_id.clone(),
                        shared_workspace_id: remote_draft.shared_workspace_id.clone(),
                        draft_key: remote_draft.draft_key(),
                    }
                } else {
                    HarnessSelectionPlan::RemoteUnsupported { target }
                }
            }
        } else if model.active_harness() == target {
            HarnessSelectionPlan::Noop
        } else {
            HarnessSelectionPlan::LocalSwitch {
                draft_key: model.active_composer_draft_key().unwrap_or_default(),
            }
        }
    };

    match plan {
        HarnessSelectionPlan::Locked => false,
        HarnessSelectionPlan::Noop => true,
        HarnessSelectionPlan::RemoteUnsupported { target } => {
            let msg = format!(
                "远端共享工作区暂不支持 {} 引擎，已保留原远端目标与草稿",
                target.label()
            );
            let id = cx
                .store
                .toast
                .borrow_mut()
                .show(ToastTone::Warning, msg.clone());
            cx.store.signals.toast_action.set(None);
            cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            let mut dirty = DirtyFlags::default();
            dirty.toast = true;
            cx.store.commit_dirty(&dirty);
            runtime.state.borrow_mut().local_notice = Some((true, msg));
            runtime.bump_local();
            false
        }
        HarnessSelectionPlan::RemoteSwitch {
            host_id,
            shared_workspace_id,
            draft_key,
        } => {
            {
                let mut st = runtime.state.borrow_mut();
                st.draft_model_overrides.remove(&draft_key);
                st.pending_dangerous_permission = None;
            }
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: Some(target),
                host_id: Some(host_id),
                shared_workspace_id: Some(shared_workspace_id),
            });
            runtime.bump_local();
            true
        }
        HarnessSelectionPlan::LocalSwitch { draft_key } => {
            {
                let mut st = runtime.state.borrow_mut();
                st.draft_model_overrides.remove(&draft_key);
                st.pending_dangerous_permission = None;
            }
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: Some(target),
                host_id: None,
                shared_workspace_id: None,
            });
            runtime.bump_overlay_local(&cx.store);
            runtime.bump_local();
            true
        }
    }
}

fn render_harness_popover_body(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let (active_harness, is_locked, remote_allowed) = {
        let model = cx.store.model.borrow();
        let locked = model.active_thread_id.is_some() || model.active_remote_thread.is_some();
        let allowed = model.remote_new_thread_draft.as_ref().map(|draft| {
            model
                .remote_capabilities_for(&draft.host_id, Some(draft.shared_workspace_id.as_str()))
                .map(|caps| caps.harnesses.clone())
                .unwrap_or_default()
        });
        (model.active_harness(), locked, allowed)
    };

    let mut col = view()
        .test_id("composer-popover-harness")
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(popover_header(
            theme,
            if is_locked {
                "当前会话引擎（已锁定）"
            } else if remote_allowed.is_some() {
                "选择远端共享工作区引擎 (Harness)"
            } else {
                "选择新会话引擎 (Harness)"
            },
        ));

    for (harness, subtitle) in [
        (HarnessKind::Codex, "OpenAI Codex App Server"),
        (HarnessKind::Pi, "Pi Coding Agent RPC"),
        (HarnessKind::Agy, "Antigravity ACP 引擎"),
    ] {
        let selected = active_harness == harness;
        let remote_unsupported = remote_allowed
            .as_ref()
            .is_some_and(|allowed| !selected && !allowed.contains(&harness));
        let cx_pick = cx.clone();
        let rt_pick = Rc::clone(runtime);
        col = col.child(popover_row(
            theme,
            &format!("harness-opt-{}", harness.code()),
            harness.label(),
            if is_locked && !selected {
                "已有会话不可切换引擎，请新建会话"
            } else if remote_unsupported {
                "远端共享工作区暂不支持该引擎"
            } else {
                subtitle
            },
            selected,
            hover_bg,
            move || {
                let _ = select_composer_harness(&cx_pick, &rt_pick, harness);
            },
        ));
    }

    if is_locked {
        col = col.child(
            view().px(px(8.)).py(px(4.)).child(
                text("已有会话绑定原始引擎，如需更换请点击「新会话」")
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            ),
        );
    }

    col.into_element()
}

/// Resolves the complete effective `(model_id, thinking_level)` for `draft_key` so
/// `UpdateThreadConfig` / `UpdateRemoteThreadConfig` ALWAYS send both fields populated (`P1-R2-1`),
/// preventing Core SQL's unconditional `UPDATE threads SET model_id = ?1, thinking_level = ?2`
/// from wiping the unmodified column to `NULL`.
pub(crate) fn resolve_effective_thread_config(
    store: &UiStore,
    runtime: &ComposerRuntime,
    draft_key: &str,
) -> (Option<String>, ThinkingLevel) {
    let (override_model, override_thinking) = {
        let st = runtime.state.borrow();
        (
            st.draft_model_overrides.get(draft_key).cloned(),
            st.draft_thinking_overrides.get(draft_key).copied(),
        )
    };
    let model = store.model.borrow();
    let effective_model = override_model
        .or_else(|| {
            model
                .active_display_thread()
                .and_then(|t| t.model_id.clone())
                .filter(|id| !id.trim().is_empty())
        })
        .or_else(|| model.active_selected_model().map(|m| m.id));
    let effective_thinking = override_thinking
        .or_else(|| model.active_display_thread().and_then(|t| t.thinking_level))
        .unwrap_or_else(|| model.active_thinking_level());
    (effective_model, effective_thinking)
}

/// Applies a user model selection strictly scoped to the active target (`P1-2`, `P1-R2-1`):
/// - Existing remote thread -> dispatches full `UiCommand::UpdateRemoteThreadConfig` (preserving thinking);
/// - Existing local thread -> dispatches full `UiCommand::UpdateThreadConfig` (preserving thinking);
/// - Local blank new-thread draft -> scoped `draft_key` override + `ManualDefaultModel` preference;
/// - Remote new-thread draft -> scoped `draft_key` override (never polluting global local default).
pub fn apply_model_selection(cx: &FeatureCtx, runtime: &ComposerRuntime, model_id: String) {
    let (draft_key, harness, local_tid, remote_target, is_remote_new) = {
        let model = cx.store.model.borrow();
        let dk = model.active_composer_draft_key().unwrap_or_default();
        let h = model.active_harness();
        let remote_t = model.active_remote_thread.as_ref().map(|rt| {
            (
                rt.host_id.clone(),
                rt.summary.thread_id.clone(),
                Some(rt.shared_workspace_id.clone()).filter(|s| !s.trim().is_empty()),
            )
        });
        let local_t = model
            .active_thread()
            .filter(|_| remote_t.is_none() && model.remote_new_thread_draft.is_none())
            .map(|t| t.id.clone());
        let is_rem_new = remote_t.is_none() && model.remote_new_thread_draft.is_some();
        (dk, h, local_t, remote_t, is_rem_new)
    };
    let (_, effective_thinking) = resolve_effective_thread_config(&cx.store, runtime, &draft_key);

    if let Some((host_id, thread_id, shared_workspace_id)) = remote_target {
        runtime
            .state
            .borrow_mut()
            .draft_model_overrides
            .insert(draft_key, model_id.clone());
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::UpdateRemoteThreadConfig {
                host_id,
                thread_id,
                shared_workspace_id,
                model_id: Some(model_id),
                thinking_level: Some(effective_thinking),
            },
        )));
    } else if let Some(thread_id) = local_tid {
        runtime
            .state
            .borrow_mut()
            .draft_model_overrides
            .insert(draft_key, model_id.clone());
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::UpdateThreadConfig {
                thread_id,
                model_id: Some(model_id),
                thinking_level: Some(effective_thinking),
            },
        )));
    } else {
        runtime
            .state
            .borrow_mut()
            .draft_model_overrides
            .insert(draft_key, model_id.clone());
        if !is_remote_new {
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::ManualDefaultModel {
                    harness,
                    model_id: Some(model_id),
                },
            ));
        }
    }
    let _ = close_composer_popover(&cx.store, runtime);
    runtime.bump_local();
}

/// Applies a user thinking-level selection strictly scoped to the active target (`P1-2`, `P1-R2-1`):
/// - Existing remote thread -> dispatches full `UiCommand::UpdateRemoteThreadConfig` (preserving model);
/// - Existing local thread -> dispatches full `UiCommand::UpdateThreadConfig` (preserving model);
/// - Local blank new-thread draft -> scoped `draft_key` override + `DefaultThinkingLevel` preference;
/// - Remote new-thread draft -> scoped `draft_key` override.
pub fn apply_thinking_selection(cx: &FeatureCtx, runtime: &ComposerRuntime, level: ThinkingLevel) {
    let (draft_key, harness, local_tid, remote_target, is_remote_new) = {
        let model = cx.store.model.borrow();
        let dk = model.active_composer_draft_key().unwrap_or_default();
        let h = model.active_harness();
        let remote_t = model.active_remote_thread.as_ref().map(|rt| {
            (
                rt.host_id.clone(),
                rt.summary.thread_id.clone(),
                Some(rt.shared_workspace_id.clone()).filter(|s| !s.trim().is_empty()),
            )
        });
        let local_t = model
            .active_thread()
            .filter(|_| remote_t.is_none() && model.remote_new_thread_draft.is_none())
            .map(|t| t.id.clone());
        let is_rem_new = remote_t.is_none() && model.remote_new_thread_draft.is_some();
        (dk, h, local_t, remote_t, is_rem_new)
    };
    let (effective_model, _) = resolve_effective_thread_config(&cx.store, runtime, &draft_key);

    if let Some((host_id, thread_id, shared_workspace_id)) = remote_target {
        runtime
            .state
            .borrow_mut()
            .draft_thinking_overrides
            .insert(draft_key, level);
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::UpdateRemoteThreadConfig {
                host_id,
                thread_id,
                shared_workspace_id,
                model_id: effective_model,
                thinking_level: Some(level),
            },
        )));
    } else if let Some(thread_id) = local_tid {
        runtime
            .state
            .borrow_mut()
            .draft_thinking_overrides
            .insert(draft_key, level);
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::UpdateThreadConfig {
                thread_id,
                model_id: effective_model,
                thinking_level: Some(level),
            },
        )));
    } else {
        runtime
            .state
            .borrow_mut()
            .draft_thinking_overrides
            .insert(draft_key, level);
        if !is_remote_new {
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::DefaultThinkingLevel {
                    harness,
                    level: Some(level),
                },
            ));
        }
    }
    let _ = close_composer_popover(&cx.store, runtime);
    runtime.bump_local();
}

fn render_model_popover_body(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let (harness, models, selected_id) = {
        let model = cx.store.model.borrow();
        let dk = model.active_composer_draft_key().unwrap_or_default();
        let h = model.active_harness();
        let list = model.active_available_models();
        let override_id = runtime
            .state
            .borrow()
            .draft_model_overrides
            .get(&dk)
            .cloned();
        let cur = override_id
            .or_else(|| {
                model
                    .active_display_thread()
                    .and_then(|t| t.model_id.clone())
                    .filter(|id| !id.trim().is_empty())
            })
            .or_else(|| model.active_selected_model().map(|m| m.id))
            .unwrap_or_else(|| model.selected_model_id.clone());
        (h, list, cur)
    };

    let cx_refresh = cx.clone();
    let rt_refresh = Rc::clone(runtime);

    let mut col = view()
        .test_id("composer-popover-model")
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            view()
                .px(px(8.))
                .py(px(4.))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(SharedString::from(format!("{} 模型列表", harness.label())))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    view()
                        .test_id("btn-popover-refresh-models")
                        .px(px(8.))
                        .h(px(28.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            cx_refresh.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::RefreshModels { harness },
                            )));
                            let _ = close_composer_popover(&cx_refresh.store, &rt_refresh);
                        })
                        .child(text("刷新").text_size(ui_font).text_color(theme.text_muted)),
                ),
        );

    if models.is_empty() {
        col = col.child(
            view().px(px(8.)).py(px(10.)).child(
                text("当前引擎暂无可用模型，请点击右上角刷新")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    } else {
        for opt in models {
            let is_sel = opt.id == selected_id;
            let ctx_desc = match opt.context_window_tokens {
                Some(win) => format!("{} · 上下文 {}", opt.id, format_compact_tokens(win)),
                None => opt.id.clone(),
            };
            let cx_pick = cx.clone();
            let rt_pick = Rc::clone(runtime);
            let opt_id = opt.id.clone();
            col = col.child(popover_row(
                theme,
                &format!("model-opt-{}", opt.id),
                &opt.label,
                &ctx_desc,
                is_sel,
                hover_bg,
                move || {
                    apply_model_selection(&cx_pick, &rt_pick, opt_id.clone());
                },
            ));
        }
    }

    col.into_element()
}

fn render_thinking_popover_body(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let hover_bg = theme.hover;
    let (levels, current) = {
        let model = cx.store.model.borrow();
        let dk = model.active_composer_draft_key().unwrap_or_default();
        let lvls = model.active_thinking_levels();
        let cur = runtime
            .state
            .borrow()
            .draft_thinking_overrides
            .get(&dk)
            .copied()
            .or_else(|| model.active_display_thread().and_then(|t| t.thinking_level))
            .unwrap_or_else(|| model.active_thinking_level());
        (lvls, cur)
    };

    let mut col = view()
        .test_id("composer-popover-thinking")
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(popover_header(theme, "思考深度 (Thinking)"));

    for level in levels {
        let selected = level == current;
        let cx_pick = cx.clone();
        let rt_pick = Rc::clone(runtime);
        col = col.child(popover_row(
            theme,
            &format!("thinking-opt-{}", level.code()),
            level.label(),
            level.code(),
            selected,
            hover_bg,
            move || {
                apply_thinking_selection(&cx_pick, &rt_pick, level);
            },
        ));
    }

    col.into_element()
}

fn render_permission_popover_body(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let is_remote = {
        let model = cx.store.model.borrow();
        model.active_remote_thread.is_some() || model.remote_new_thread_draft.is_some()
    };
    let mut col = view()
        .test_id("composer-popover-permission")
        .p(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.));

    if is_remote {
        return col
            .child(popover_header(theme, "权限与执行模式"))
            .child(
                view().px(px(8.)).py(px(10.)).child(
                    text("远端会话与远端新稿不支持切换本地权限模式")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            )
            .into_element();
    }

    let snap = select_composer_agy_mode(&cx.store);

    let Some(mode_view) = snap.mode_view else {
        return col
            .child(popover_header(theme, "权限与执行模式"))
            .child(
                view().px(px(8.)).py(px(10.)).child(
                    text("当前引擎无独立权限模式切换")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            )
            .into_element();
    };

    let active_mode_id = if mode_view.thread_id.is_none() && snap.harness == HarnessKind::Codex {
        active_staged_local_codex_permission_mode(&cx.store).unwrap_or_default()
    } else {
        mode_view.mode_id.clone()
    };

    let header = match snap.harness {
        HarnessKind::Agy => "agy 执行与权限模式 (ACP)",
        HarnessKind::Codex => "Codex 权限档位",
        HarnessKind::Pi => "权限模式",
    };
    col = col.child(popover_header(theme, header));

    let options: Vec<AgyModeOption> = if !mode_view.available_modes.is_empty() {
        mode_view.available_modes.clone()
    } else if snap.harness == HarnessKind::Codex {
        codex_permission_catalog()
    } else {
        AgyModeOption::default_catalog()
    };

    for opt in options {
        let selected = active_mode_id.eq_ignore_ascii_case(&opt.id);
        let is_auto_blocked = snap.harness == HarnessKind::Agy
            && !mode_view.allow_auto
            && AgyModeOption::is_auto_mode_id(&opt.id);
        let desc = if is_auto_blocked {
            "新会话需确认首轮后才可开启 Auto"
        } else {
            opt.description.as_deref().unwrap_or(opt.code_tag())
        };

        let cx_pick = cx.clone();
        let rt_pick = Rc::clone(runtime);
        let opt_id = opt.id.clone();

        col = col.child(popover_row(
            theme,
            &format!("perm-opt-{}", opt.id),
            opt.display_label(),
            desc,
            selected,
            hover_bg,
            move || {
                if is_auto_blocked {
                    return;
                }
                let _ = close_composer_popover(&cx_pick.store, &rt_pick);
                let _ = request_permission_mode_change(&cx_pick, &rt_pick, opt_id.clone());
            },
        ));
    }

    col.into_element()
}

/// Requests a permission/execution mode change for the currently active local session or local
/// Codex new-thread draft (`WO-209b`, `P0-01`).
///
/// - Strictly refuses remote threads and remote new-thread drafts (zero state change, zero commands).
/// - Never sends `UiCommand::StageNewCodexThreadPermission` early: for local Codex new-thread
///   drafts, non-dangerous modes are staged into `UiStore::transient.staged_local_codex_permission`
///   bound to `(workspace_id, draft_key, local_new_draft_generation)`, while dangerous modes open
///   a scoped [`PendingDangerousPermission`] confirmation dialog.
pub fn request_permission_mode_change(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    mode_id: String,
) -> bool {
    let (harness, thread_id, workspace_id, draft_key, allow_auto) = {
        let model = cx.store.model.borrow();
        if model.active_remote_thread.is_some() || model.remote_new_thread_draft.is_some() {
            return false;
        }
        let harness = model.active_harness();
        let active_tid = model
            .active_thread_id
            .clone()
            .filter(|tid| !workbench_core::model::WorkbenchStore::is_optimistic_thread_id(tid));
        let ws_id = model
            .active_thread()
            .map(|t| t.workspace_id.clone())
            .unwrap_or_else(|| model.active_workspace_id.clone());
        let dk = model.active_composer_draft_key().unwrap_or_default();
        let allow_auto = model
            .active_agy_mode_view()
            .map(|v| v.allow_auto)
            .unwrap_or(false);
        (harness, active_tid, ws_id, dk, allow_auto)
    };
    let draft_generation = cx.store.local_new_draft_generation();

    match harness {
        HarnessKind::Pi => false,
        HarnessKind::Agy => {
            let Some(tid) = thread_id else {
                return false;
            };
            if !allow_auto && AgyModeOption::is_auto_mode_id(&mode_id) {
                return false;
            }
            if AgyModeOption::is_dangerously_skip_permissions_mode_id(&mode_id) {
                runtime.state.borrow_mut().pending_dangerous_permission =
                    Some(PendingDangerousPermission {
                        thread_id: Some(tid),
                        workspace_id,
                        draft_key,
                        draft_generation,
                        harness,
                        mode_id,
                    });
                runtime.bump_overlay_local(&cx.store);
                return true;
            }
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::SetAgySessionMode {
                    thread_id: tid,
                    mode_id,
                },
            )));
            true
        }
        HarnessKind::Codex => {
            let normalized = normalize_codex_permission_mode(&mode_id)
                .unwrap_or_else(|| CODEX_MODE_AUTO.to_owned());
            if is_codex_full_access_mode(&normalized) {
                runtime.state.borrow_mut().pending_dangerous_permission =
                    Some(PendingDangerousPermission {
                        thread_id,
                        workspace_id,
                        draft_key,
                        draft_generation,
                        harness: HarnessKind::Codex,
                        mode_id: normalized,
                    });
                runtime.bump_overlay_local(&cx.store);
                return true;
            }
            if let Some(tid) = thread_id {
                cx.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::SetThreadPermissionMode {
                        thread_id: tid,
                        mode_id: normalized,
                    },
                )));
                true
            } else {
                cx.store
                    .transient
                    .borrow_mut()
                    .staged_local_codex_permission = Some(ScopedNewCodexPermission {
                    workspace_id,
                    draft_key,
                    draft_generation,
                    mode_id: normalized,
                });
                let mut dirty = DirtyFlags::default();
                dirty.composer = true;
                dirty.transient = true;
                cx.store.commit_dirty(&dirty);
                runtime.bump_local();
                true
            }
        }
    }
}

/// Confirms the active [`PendingDangerousPermission`] ONLY if `(workspace_id, draft_key,
/// draft_generation)`, thread target, local-only constraint, and harness still match live state
/// (`WO-209b`, `P0-01`).
///
/// For local Codex new-thread drafts, writes `UiStore::transient.staged_local_codex_permission`
/// and NEVER sends `UiCommand::StageNewCodexThreadPermission` ahead of submit.
pub fn confirm_pending_dangerous_permission(cx: &FeatureCtx, runtime: &ComposerRuntime) -> bool {
    let pending = runtime
        .state
        .borrow_mut()
        .pending_dangerous_permission
        .take();
    let Some(pending) = pending else {
        runtime.bump_overlay_local(&cx.store);
        return false;
    };

    if !is_pending_dangerous_permission_valid(&cx.store, &pending) {
        let msg = "权限确认已失效，目标会话已变更".to_owned();
        let id = cx
            .store
            .toast
            .borrow_mut()
            .show(ToastTone::Warning, msg.clone());
        cx.store.signals.toast_action.set(None);
        cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.toast = true;
        cx.store.commit_dirty(&dirty);
        runtime.state.borrow_mut().local_notice = Some((true, msg));
        runtime.bump_overlay_local(&cx.store);
        runtime.bump_local();
        return false;
    }

    match (pending.harness, pending.thread_id) {
        (HarnessKind::Codex, None) => {
            cx.store
                .transient
                .borrow_mut()
                .staged_local_codex_permission = Some(ScopedNewCodexPermission {
                workspace_id: pending.workspace_id,
                draft_key: pending.draft_key,
                draft_generation: pending.draft_generation,
                mode_id: pending.mode_id,
            });
            let mut dirty = DirtyFlags::default();
            dirty.composer = true;
            dirty.transient = true;
            cx.store.commit_dirty(&dirty);
            runtime.bump_overlay_local(&cx.store);
            runtime.bump_local();
            true
        }
        (HarnessKind::Codex, Some(tid)) => {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::SetThreadPermissionMode {
                    thread_id: tid,
                    mode_id: pending.mode_id,
                },
            )));
            runtime.bump_overlay_local(&cx.store);
            runtime.bump_local();
            true
        }
        (HarnessKind::Agy, Some(tid)) => {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::SetAgySessionMode {
                    thread_id: tid,
                    mode_id: pending.mode_id,
                },
            )));
            runtime.bump_overlay_local(&cx.store);
            runtime.bump_local();
            true
        }
        _ => {
            runtime.bump_overlay_local(&cx.store);
            false
        }
    }
}

fn popover_header(theme: &NshTheme, title: &str) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    view()
        .px(px(8.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.line)
        .child(
            text(SharedString::from(title.to_owned()))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .into_element()
}

fn popover_row(
    theme: &NshTheme,
    test_id: &str,
    title: &str,
    subtitle: &str,
    selected: bool,
    hover_bg: Hsla,
    on_press: impl Fn() + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let active_bg = theme.active;
    view()
        .test_id(test_id)
        .px(px(10.))
        .py(px(6.))
        .rounded(theme.r_control)
        .cursor_pointer()
        .bg(if selected {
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
                    text(SharedString::from(title.to_owned()))
                        .text_size(ui_font)
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(theme.text)
                        .truncate(),
                )
                .when(!subtitle.is_empty(), |col| {
                    col.child(
                        text(SharedString::from(subtitle.to_owned()))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    )
                }),
        )
        .when(selected, |row| {
            row.child(
                text("✓")
                    .text_size(ui_font)
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.brand),
            )
        })
        .into_element()
}
