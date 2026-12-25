//! Empty-state new session view (`QuickStartMode`, workspace context, `DraggedThreadRef` drop
//! guidance, and non-stealing F6 focus behavior; `WO-207`).

use nsh_core::prelude::*;
use workbench_core::theme::SignalPriority;

use crate::config::{APP_DISPLAY_NAME, APP_SLOGAN};
use crate::contracts::{DraggedThreadRef, FeatureCtx, UiIntent};
use crate::theme::NshTheme;

/// Pure empty-state quick-start mode derived from actual workspace, draft, and core error (`005` / D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickStartMode {
    PickWorkspace,
    Ready,
    ResumeDraft,
    Blocked,
}

impl QuickStartMode {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::PickWorkspace => "选择工作区",
            Self::Ready => "就绪 · 可直接开始",
            Self::ResumeDraft => "存在未发送草稿",
            Self::Blocked => "后台核心待恢复",
        }
    }

    pub const fn primary_action_label(self) -> &'static str {
        match self {
            Self::PickWorkspace => "打开本地工作区",
            Self::Ready => "切换工作区",
            Self::ResumeDraft => "新建空白会话",
            Self::Blocked => "查看连接设置",
        }
    }

    pub const fn guidance_text(self) -> &'static str {
        match self {
            Self::PickWorkspace => "先选择一个本地项目目录，再在下方输入框开始你的第一轮对话。",
            Self::Ready => "在下方输入框直接提问，或将左侧会话拖入此处作为引用上下文。",
            Self::ResumeDraft => "当前工作区保留着未发送草稿，你可以继续编辑或在下方直接发送。",
            Self::Blocked => "检测到后台核心异常，请先检查核心状态或重启连接后再发送。",
        }
    }
}

/// Derives the pure [`QuickStartMode`] from workspace, draft, and error flags.
pub const fn derive_quick_start_mode(
    has_workspace: bool,
    has_any_draft: bool,
    has_core_error: bool,
) -> QuickStartMode {
    if has_core_error {
        QuickStartMode::Blocked
    } else if !has_workspace {
        QuickStartMode::PickWorkspace
    } else if has_any_draft {
        QuickStartMode::ResumeDraft
    } else {
        QuickStartMode::Ready
    }
}

/// Renders the centered empty-state new session view (`>= 15px` UI typography, accepts
/// `DraggedThreadRef` drops to attach thread references, never claims `Transcript` F6 focus).
pub fn render_empty_state(
    cx: &FeatureCtx,
    theme: &NshTheme,
    content_width: f32,
    watchdog_section: Option<AnyElement>,
) -> AnyElement {
    let (workspace_label, is_remote_draft, has_workspace, has_any_draft, harness_label) = {
        let model = cx.store.model.borrow();
        let active_remote = model.remote_new_thread_draft.as_ref();
        let is_remote = active_remote.is_some();
        let ws_label = if let Some(draft) = active_remote {
            draft.header_label()
        } else if let Some(ws) = model.active_workspace() {
            ws.name.clone()
        } else if model.workspaces.is_empty() {
            "选择本地工作区…".to_string()
        } else {
            model.workspaces[0].name.clone()
        };
        let has_ws = is_remote || !model.workspaces.is_empty();
        let draft_key = model.active_composer_draft_key();
        let draft = model.draft_payload_for(draft_key.as_deref());
        let has_draft = !draft.text.trim().is_empty()
            || !draft.references.is_empty()
            || !draft.annotations.is_empty()
            || !draft.images.is_empty();
        let harness = model.active_harness().label().to_string();
        (ws_label, is_remote, has_ws, has_draft, harness)
    };

    let has_core_error = cx.store.signals.recovery_error.get_untracked().is_some()
        || cx.store.transient.borrow().startup_error.is_some();
    let mode = derive_quick_start_mode(has_workspace, has_any_draft, has_core_error);

    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let title_font = px(24.0);
    let hover_bg = theme.hover;
    let mode_priority = match mode {
        QuickStartMode::Blocked => SignalPriority::Error,
        QuickStartMode::PickWorkspace => SignalPriority::Pending,
        QuickStartMode::ResumeDraft => SignalPriority::Running,
        QuickStartMode::Ready => SignalPriority::Success,
    };
    let mode_sig = theme.signal(mode_priority);

    let cx_ws = cx.clone();
    let cx_primary = cx.clone();
    let cx_menu = cx.clone();
    let cx_drop = cx.clone();

    let workspace_pill = view()
        .test_id("btn-empty-workspace-picker")
        .px(px(12.))
        .py(px(6.))
        .rounded(theme.r_control)
        .bg(theme.raised)
        .border_1()
        .border_color(theme.line)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_press(move || {
            if is_remote_draft {
                cx_ws.dispatch(UiIntent::NewThread {
                    workspace_id: None,
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                });
            } else {
                cx_ws.dispatch(UiIntent::OpenWorkspacePicker);
            }
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(
            text(if is_remote_draft {
                "远端工作区"
            } else {
                "当前工作区"
            })
            .text_size(ui_font)
            .text_color(theme.text_faint),
        )
        .child(
            text(SharedString::from(workspace_label))
                .text_size(ui_font)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(format!("· {harness_label}")))
                .text_size(ui_font)
                .text_color(theme.text_muted),
        );

    let quick_start_card = view()
        .test_id("empty-quickstart-card")
        .w_full()
        .p(px(16.))
        .rounded(theme.r_shell)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(view().size(px(8.)).rounded_full().bg(mode_sig.dot))
                        .child(
                            text(mode.badge_label())
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .test_id("btn-empty-quickstart-primary")
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.ink)
                                .cursor_pointer()
                                .on_press(move || match mode {
                                    QuickStartMode::PickWorkspace | QuickStartMode::Ready => {
                                        cx_primary.dispatch(UiIntent::OpenWorkspacePicker);
                                    }
                                    QuickStartMode::ResumeDraft => {
                                        cx_primary.dispatch(UiIntent::NewThread {
                                            workspace_id: None,
                                            harness: None,
                                            host_id: None,
                                            shared_workspace_id: None,
                                        });
                                    }
                                    QuickStartMode::Blocked => {
                                        cx_primary.dispatch(UiIntent::OpenSettings(
                                            crate::window::SettingsSection::Monitor,
                                        ));
                                    }
                                })
                                .child(
                                    text(mode.primary_action_label())
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ink_fg),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-empty-new-thread-menu")
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_menu.dispatch(UiIntent::OpenNewThreadMenu);
                                })
                                .child(
                                    text("选择引擎新建")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                        ),
                ),
        )
        .child(
            text(mode.guidance_text())
                .text_size(ui_font)
                .text_color(theme.text_muted),
        );

    let drag_hint_card = view()
        .test_id("empty-drag-ref-zone")
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .can_drop(CanDrop::new(|value: &DragValue| {
            value.downcast_ref::<DraggedThreadRef>().is_some()
        }))
        .on_drop(move |event: &DragEvent| {
            if let Some(dragged) = event.value.downcast_ref::<DraggedThreadRef>() {
                cx_drop.dispatch(UiIntent::AttachReference {
                    target_thread_id: None,
                    reference: dragged.0.clone(),
                });
            }
        })
        .child(
            text("拖入会话引用：支持从侧栏拖拽任意会话到此区域，自动附加为新会话参考上下文。")
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );

    scroll()
        .test_id("workbench-empty-state")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .child(
            view()
                .w_full()
                .px(px(24.))
                .py(px(32.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    view()
                        .w_full()
                        .max_w(px(content_width))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(16.))
                        .child(
                            view()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    text(APP_DISPLAY_NAME)
                                        .text_size(title_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text),
                                )
                                .child(
                                    text(APP_SLOGAN)
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(workspace_pill)
                        .child(quick_start_card)
                        .child(drag_hint_card)
                        .when_some(watchdog_section, |col, wd| col.child(wd)),
                ),
        )
        .into_element()
}
