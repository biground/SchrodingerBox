//! Global cross-session scratchpad panel (`WO-138`):
//! - Globally shared across all workspaces and threads, persisted in SQLite (`global_scratchpad_drafts`).
//! - Upper editor supports multi-line text + image/file attachments (file picker & clipboard paste),
//!   strictly without any model / thinking / execution-mode controls.
//! - Lower draft list supports search/filtering, edit, delete, and safe send-to-composer flow:
//!   - Empty main composer -> fills pending composer area (never auto-sends), focuses composer,
//!     and removes the draft from the list.
//!   - Non-empty main composer (text, images, files, annotations, references, or confirmed slash) ->
//!     opens a 3-way conflict modal (`保存当前内容为草稿并替换` / `直接替换` / `取消`).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, Context, Entity, Image, InteractiveElement, IntoElement, ObjectFit, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage as _, Subscription, Task, Window, div, img,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
use gpui_kit_assets::IconName;
use workbench_core::model::{FilePathAttachment, ImageAttachment};
use workbench_core::store::GlobalScratchpadDraft;

use crate::layout::WorkbenchShell;
use crate::theme::GpuiTheme;

/// Snapshot of the active main composer's pending content used for conflict detection (`WO-138`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposerContentSnapshot {
    pub text: String,
    pub images: Vec<ImageAttachment>,
    pub files: Vec<FilePathAttachment>,
    pub annotation_count: usize,
    pub reference_count: usize,
    pub has_confirmed_slash: bool,
}

impl ComposerContentSnapshot {
    /// Returns `true` only when the main composer has no text, no attachments, no annotations,
    /// no references, and no confirmed slash command.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.images.is_empty()
            && self.files.is_empty()
            && self.annotation_count == 0
            && self.reference_count == 0
            && !self.has_confirmed_slash
    }

    /// Returns `true` when there is text or attachments that can be persisted as a global draft.
    pub fn has_savable_draft_content(&self) -> bool {
        !self.text.trim().is_empty() || !self.images.is_empty() || !self.files.is_empty()
    }

    pub fn text_preview(&self) -> String {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            "（无正文文本）".to_string()
        } else {
            truncate_chars_ellipsis(trimmed, 120)
        }
    }
}

/// Modal state shown when sending a global draft to a non-empty main composer (`WO-138`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadSendConflictState {
    pub draft_id: String,
    pub draft_preview: String,
    pub composer_text_preview: String,
    pub composer_image_count: usize,
    pub composer_file_count: usize,
    pub composer_annotation_count: usize,
    pub composer_reference_count: usize,
    pub composer_has_confirmed_slash: bool,
}

/// User decision in the 3-way scratchpad send conflict dialog (`WO-138`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchpadConflictResolution {
    SaveCurrentAndReplace,
    DirectReplace,
    Cancel,
}

/// Result of evaluating whether sending a draft into the main composer requires conflict confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScratchpadSendDecision {
    ApplyDirectly { draft: GlobalScratchpadDraft },
    NeedsConfirmation(ScratchpadSendConflictState),
}

/// Outcome of resolving a scratchpad send conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadConflictOutcome {
    pub applied_draft: GlobalScratchpadDraft,
    pub saved_previous_draft: Option<GlobalScratchpadDraft>,
}

/// Pure conflict check: empty composer applies directly; any text, attachment, annotation,
/// reference, or confirmed slash triggers the 3-way conflict modal.
pub fn evaluate_send_draft_to_composer(
    draft: &GlobalScratchpadDraft,
    composer: &ComposerContentSnapshot,
) -> ScratchpadSendDecision {
    if composer.is_empty() {
        return ScratchpadSendDecision::ApplyDirectly {
            draft: draft.clone(),
        };
    }
    let draft_preview = if draft.content.trim().is_empty() {
        format!("（{} 个附件）", draft.attachment_count())
    } else {
        truncate_chars_ellipsis(draft.content.trim(), 80)
    };
    ScratchpadSendDecision::NeedsConfirmation(ScratchpadSendConflictState {
        draft_id: draft.id.clone(),
        draft_preview,
        composer_text_preview: composer.text_preview(),
        composer_image_count: composer.images.len(),
        composer_file_count: composer.files.len(),
        composer_annotation_count: composer.annotation_count,
        composer_reference_count: composer.reference_count,
        composer_has_confirmed_slash: composer.has_confirmed_slash,
    })
}

/// Pure state transition applying one of the 3 conflict resolutions to `drafts`.
/// Guarantees that when a draft is sent (`SaveCurrentAndReplace` or `DirectReplace`),
/// it is removed from `drafts`; `Cancel` mutates nothing and returns `None`.
pub fn apply_scratchpad_conflict_resolution(
    drafts: &mut Vec<GlobalScratchpadDraft>,
    draft_id: &str,
    composer: &ComposerContentSnapshot,
    resolution: ScratchpadConflictResolution,
    new_saved_draft_id: String,
    source_thread_title: Option<String>,
    now_ms: i64,
) -> Option<ScratchpadConflictOutcome> {
    if resolution == ScratchpadConflictResolution::Cancel {
        return None;
    }
    let pos = drafts.iter().position(|d| d.id == draft_id)?;
    let applied_draft = drafts.remove(pos);

    let saved_previous_draft = match resolution {
        ScratchpadConflictResolution::SaveCurrentAndReplace
            if composer.has_savable_draft_content() =>
        {
            let saved = GlobalScratchpadDraft {
                id: new_saved_draft_id,
                content: composer.text.clone(),
                images: composer.images.clone(),
                files: composer.files.clone(),
                source_thread_title,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            drafts.insert(0, saved.clone());
            Some(saved)
        }
        ScratchpadConflictResolution::SaveCurrentAndReplace
        | ScratchpadConflictResolution::DirectReplace => None,
        ScratchpadConflictResolution::Cancel => unreachable!(),
    };

    Some(ScratchpadConflictOutcome {
        applied_draft,
        saved_previous_draft,
    })
}

/// Pure helper for the main composer's "保存到草稿" button.
/// Returns `Some(new_draft)` and inserts it at the top of `drafts` when the composer has
/// savable text or attachments; returns `None` when empty.
pub fn save_composer_snapshot_as_draft(
    drafts: &mut Vec<GlobalScratchpadDraft>,
    composer: &ComposerContentSnapshot,
    new_draft_id: String,
    source_thread_title: Option<String>,
    now_ms: i64,
) -> Option<GlobalScratchpadDraft> {
    if !composer.has_savable_draft_content() {
        return None;
    }
    let draft = GlobalScratchpadDraft {
        id: new_draft_id,
        content: composer.text.clone(),
        images: composer.images.clone(),
        files: composer.files.clone(),
        source_thread_title,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    drafts.insert(0, draft.clone());
    Some(draft)
}

/// Formats badge text for the main composer's "打开草稿" button (`None` when 0 drafts).
pub fn format_scratchpad_badge_label(draft_count: usize) -> Option<String> {
    if draft_count == 0 {
        None
    } else if draft_count > 99 {
        Some("99+".to_string())
    } else {
        Some(draft_count.to_string())
    }
}

/// Formats a compact human-readable relative timestamp for a scratchpad draft card.
pub fn format_scratchpad_relative_time(updated_at_ms: i64, now_ms: i64) -> String {
    let diff_secs = (now_ms.saturating_sub(updated_at_ms)) / 1000;
    if diff_secs < 60 {
        "刚刚".to_string()
    } else if diff_secs < 3600 {
        format!("{} 分钟前", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{} 小时前", diff_secs / 3600)
    } else {
        format!("{} 天前", diff_secs / 86_400)
    }
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn truncate_chars_ellipsis(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        if let Some(ch) = chars.next() {
            out.push(ch);
        } else {
            return out;
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Interactive UI state for the global Scratchpad tab owned by `WorkbenchShell`.
pub struct ScratchpadPanelState {
    pub drafts: Vec<GlobalScratchpadDraft>,
    pub editing_draft_id: Option<String>,
    pub editor_images: Vec<ImageAttachment>,
    pub editor_files: Vec<FilePathAttachment>,
    pub textarea: Entity<TextareaState>,
    pub search_input: Entity<InputState>,
    pub send_conflict: Option<ScratchpadSendConflictState>,
    pub file_picker_task: Option<Task<()>>,
    pub _subscriptions: Vec<Subscription>,
}

impl ScratchpadPanelState {
    pub fn editor_has_content(&self, cx: &gpui::App) -> bool {
        !self.textarea.read(cx).value().trim().is_empty()
            || !self.editor_images.is_empty()
            || !self.editor_files.is_empty()
    }
}

pub struct ScratchpadRenderProps<'a> {
    pub state: &'a ScratchpadPanelState,
    pub thumb_cache: &'a std::collections::BTreeMap<String, Arc<Image>>,
}

/// Renders the global Scratchpad tab (`草稿纸`):
/// - Upper half: multi-line text + attachment editor (NO model / thinking / mode controls)
///   with `保存草稿` / `更新草稿` primary button.
/// - Lower half: searchable global draft list with `送到主输入框` / `编辑` / `删除`.
pub fn render_scratchpad_tab(
    theme: &GpuiTheme,
    props: ScratchpadRenderProps<'_>,
    _window: &mut Window,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let state = props.state;
    let is_editing = state.editing_draft_id.is_some();
    let editor_has_content = state.editor_has_content(cx);
    let query = state.search_input.read(cx).value().to_string();
    let filtered: Vec<&GlobalScratchpadDraft> = state
        .drafts
        .iter()
        .filter(|d| d.matches_query(&query))
        .collect();
    let total_count = state.drafts.len();
    let now_ms = now_epoch_ms();
    let paste_shell = cx.weak_entity();

    let scope_bar = div()
        .id("scratchpad-scope-bar")
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .child(
                    svg()
                        .path(IconName::Globe.path())
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(theme.signal_running),
                )
                .child(
                    div()
                        .text_size(theme.fonts.caption())
                        .text_color(theme.text_muted)
                        .truncate()
                        .child("全局共享 · 所有会话可见"),
                ),
        )
        .child(
            div()
                .text_size(theme.fonts.meta())
                .text_color(theme.text_faint)
                .flex_shrink_0()
                .child("无模型绑定"),
        );

    let editor_card = div()
        .id("scratchpad-editor-card")
        .flex_shrink_0()
        .rounded(px(12.))
        .bg(theme.floating)
        .border_1()
        .border_color(if is_editing {
            theme.brand.opacity(0.55)
        } else {
            theme.line_strong
        })
        .shadow(theme.sh_floating.clone())
        .overflow_hidden()
        .flex()
        .flex_col()
        .when(is_editing, |card| {
            card.child(
                div()
                    .id("scratchpad-editing-banner")
                    .px(px(12.))
                    .py(px(7.))
                    .bg(theme.brand.opacity(0.12))
                    .border_b_1()
                    .border_color(theme.brand.opacity(0.28))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w(px(0.))
                            .child(
                                svg()
                                    .path(IconName::Pencil.path())
                                    .size(px(14.))
                                    .flex_shrink_0()
                                    .text_color(theme.brand),
                            )
                            .child(
                                div()
                                    .text_size(theme.fonts.caption())
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.brand)
                                    .truncate()
                                    .child("正在编辑已有草稿"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-scratchpad-cancel-edit")
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .active(|s| s.bg(theme.active))
                            .flex()
                            .items_center()
                            .text_size(theme.fonts.caption())
                            .text_color(theme.text)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_scratchpad_edit(window, cx);
                            }))
                            .child("取消编辑"),
                    ),
            )
        })
        .when(
            !state.editor_images.is_empty() || !state.editor_files.is_empty(),
            |card| {
                card.child(
                    div()
                        .id("scratchpad-editor-attachments")
                        .px(px(12.))
                        .pt(px(10.))
                        .pb(px(4.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .children(state.editor_images.iter().enumerate().map(|(ix, att)| {
                            let rm_id = att.id.clone();
                            let preview_att = att.clone();
                            let thumb = props.thumb_cache.get(&att.sha256);
                            div()
                                .id(("scratchpad-ed-img", ix))
                                .h(px(30.))
                                .pl(px(4.))
                                .pr(px(4.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .max_w(px(200.))
                                .child(
                                    div()
                                        .id(("scratchpad-ed-img-preview", ix))
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w(px(0.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.preview_scratchpad_image(
                                                preview_att.clone(),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(if let Some(image) = thumb {
                                            img(image.clone())
                                                .w(px(22.))
                                                .h(px(22.))
                                                .rounded(px(4.))
                                                .object_fit(ObjectFit::Cover)
                                                .into_any_element()
                                        } else {
                                            svg()
                                                .path(IconName::Palette.path())
                                                .size(px(14.))
                                                .flex_shrink_0()
                                                .text_color(theme.text_muted)
                                                .into_any_element()
                                        })
                                        .child(
                                            div()
                                                .min_w(px(0.))
                                                .truncate()
                                                .text_size(theme.fonts.caption())
                                                .text_color(theme.text)
                                                .child(att.display_name()),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(("scratchpad-ed-img-rm", ix))
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(theme.r_chip)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_scratchpad_editor_image(rm_id.clone(), cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(IconName::X.path())
                                                .size(px(12.))
                                                .text_color(theme.text_muted),
                                        ),
                                )
                        }))
                        .children(state.editor_files.iter().enumerate().map(|(ix, f)| {
                            let rm_path = f.path.clone();
                            let icon = if f.is_dir {
                                IconName::Folder
                            } else {
                                IconName::FileText
                            };
                            div()
                                .id(("scratchpad-ed-file", ix))
                                .h(px(30.))
                                .pl(px(8.))
                                .pr(px(4.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .max_w(px(210.))
                                .child(
                                    svg()
                                        .path(icon.path())
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(theme.fonts.caption())
                                        .text_color(theme.text)
                                        .child(f.display_name()),
                                )
                                .child(
                                    div()
                                        .id(("scratchpad-ed-file-rm", ix))
                                        .w(px(20.))
                                        .h(px(20.))
                                        .rounded(theme.r_chip)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_scratchpad_editor_file(rm_path.clone(), cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(IconName::X.path())
                                                .size(px(12.))
                                                .text_color(theme.text_muted),
                                        ),
                                )
                        })),
                )
            },
        )
        .child(
            div()
                .px(px(10.))
                .py(px(6.))
                .min_h(px(76.))
                .max_h(px(180.))
                .overflow_hidden()
                .child(
                    Textarea::new(&state.textarea)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(theme.typo.ui_size))
                        .line_height(px(24.))
                        .text_color(theme.text)
                        .bg(gpui::transparent_black())
                        .on_paste(move |clipboard, _window, cx| {
                            paste_shell
                                .update(cx, |this, cx| {
                                    this.paste_clipboard_item_into_scratchpad(clipboard, cx)
                                })
                                .unwrap_or(false)
                        }),
                ),
        )
        .child(
            div()
                .id("scratchpad-editor-toolbar")
                .h(px(42.))
                .px(px(8.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .id("btn-scratchpad-attach")
                        .h(px(30.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .active(|s| s.bg(theme.active))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .tooltip(|window, cx| {
                            Tooltip::new("添加图片或文件附件（也支持直接粘贴图片）")
                                .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_scratchpad_file_picker(window, cx);
                        }))
                        .child(
                            svg()
                                .path(IconName::Plus.path())
                                .size(px(15.))
                                .text_color(theme.text_muted),
                        )
                        .child(
                            div()
                                .text_size(theme.fonts.caption())
                                .text_color(theme.text_muted)
                                .child("附件"),
                        ),
                )
                .when(editor_has_content, |bar| {
                    bar.child(
                        div()
                            .id("btn-scratchpad-clear")
                            .w(px(30.))
                            .h(px(30.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .active(|s| s.bg(theme.active))
                            .flex()
                            .items_center()
                            .justify_center()
                            .tooltip(|window, cx| Tooltip::new("清空编辑区").build(window, cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_scratchpad_editor(window, cx);
                            }))
                            .child(
                                svg()
                                    .path(IconName::X.path())
                                    .size(px(15.))
                                    .text_color(theme.text_muted),
                            ),
                    )
                })
                .child(div().flex_1())
                .child(
                    div()
                        .id("btn-scratchpad-save")
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(theme.r_md)
                        .bg(if editor_has_content {
                            theme.brand
                        } else {
                            theme.raised
                        })
                        .when(editor_has_content, |btn| {
                            btn.cursor_pointer()
                                .shadow(theme.primary_button_metallic_shadow())
                                .hover(|s| s.bg(theme.brand_hover))
                                .active(|s| s.bg(theme.brand_press))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_scratchpad_editor_draft(window, cx);
                                }))
                        })
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            svg()
                                .path(IconName::Check.path())
                                .size(px(15.))
                                .text_color(if editor_has_content {
                                    theme.brand_fg
                                } else {
                                    theme.text_ghost
                                }),
                        )
                        .child(
                            div()
                                .text_size(theme.fonts.caption())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if editor_has_content {
                                    theme.brand_fg
                                } else {
                                    theme.text_ghost
                                })
                                .child(if is_editing { "更新草稿" } else { "保存草稿" }),
                        ),
                ),
        );

    let search_row = div()
        .id("scratchpad-list-header")
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h(px(34.))
                .px(px(8.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    svg()
                        .path(IconName::Search.path())
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(theme.text_faint),
                )
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Input::new(&state.search_input)
                            .appearance(false)
                            .bordered(false)
                            .text_size(px(theme.typo.caption_size)),
                    ),
                ),
        )
        .child(
            div()
                .text_size(theme.fonts.meta())
                .text_color(theme.text_faint)
                .flex_shrink_0()
                .child(format!("共 {total_count} 条")),
        );

    let mut list_scroll = div()
        .id("scratchpad-drafts-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(14.))
        .pb(px(16.))
        .pt(px(8.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if filtered.is_empty() {
        list_scroll = list_scroll.child(
            div()
                .py(px(28.))
                .px(px(12.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .child(
                    svg()
                        .path(IconName::FileText.path())
                        .size(px(26.))
                        .text_color(theme.text_ghost),
                )
                .child(
                    div()
                        .text_size(theme.fonts.caption())
                        .text_color(theme.text_faint)
                        .child(if total_count == 0 {
                            "还没有全局草稿，在上方随手记下待发想法或附件吧"
                        } else {
                            "没有匹配当前筛选条件的草稿"
                        }),
                ),
        );
    } else {
        for (ix, draft) in filtered.into_iter().enumerate() {
            let is_this_editing = state.editing_draft_id.as_deref() == Some(draft.id.as_str());
            let draft_id_send = draft.id.clone();
            let draft_id_edit = draft.id.clone();
            let draft_id_del = draft.id.clone();
            let time_label = format_scratchpad_relative_time(draft.updated_at_ms, now_ms);
            let source_label = draft
                .source_thread_title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("全局草稿纸")
                .to_string();
            let body_text = if draft.content.trim().is_empty() {
                None
            } else {
                Some(truncate_chars_ellipsis(draft.content.trim(), 180))
            };
            let img_count = draft.images.len();
            let file_count = draft.files.len();

            list_scroll = list_scroll.child(
                div()
                    .id(("scratchpad-draft-card", ix))
                    .flex_shrink_0()
                    .p(px(12.))
                    .rounded(px(12.))
                    .bg(theme.raised)
                    .border_1()
                    .border_color(if is_this_editing {
                        theme.brand.opacity(0.6)
                    } else {
                        theme.line
                    })
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(match body_text {
                        Some(text) => div()
                            .text_size(theme.fonts.caption())
                            .line_height(px(22.))
                            .text_color(theme.text)
                            .whitespace_normal()
                            .child(text),
                        None => div()
                            .text_size(theme.fonts.caption())
                            .text_color(theme.text_faint)
                            .child("（仅附件草稿）"),
                    })
                    .when(img_count > 0 || file_count > 0, |card| {
                        card.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .when(img_count > 0, |row| {
                                    row.child(
                                        div()
                                            .h(px(24.))
                                            .px(px(7.))
                                            .rounded(theme.r_chip)
                                            .bg(theme.inset)
                                            .border_1()
                                            .border_color(theme.line)
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .child(
                                                svg()
                                                    .path(IconName::Palette.path())
                                                    .size(px(13.))
                                                    .text_color(theme.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme.fonts.meta())
                                                    .text_color(theme.text_muted)
                                                    .child(format!("{img_count} 张图片")),
                                            ),
                                    )
                                })
                                .children(draft.files.iter().take(3).enumerate().map(|(fx, f)| {
                                    div()
                                        .id(("scratchpad-card-file", ix * 100 + fx))
                                        .h(px(24.))
                                        .px(px(7.))
                                        .max_w(px(180.))
                                        .rounded(theme.r_chip)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.line)
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(
                                            svg()
                                                .path(if f.is_dir {
                                                    IconName::Folder.path()
                                                } else {
                                                    IconName::FileText.path()
                                                })
                                                .size(px(13.))
                                                .flex_shrink_0()
                                                .text_color(theme.text_muted),
                                        )
                                        .child(
                                            div()
                                                .min_w(px(0.))
                                                .truncate()
                                                .text_size(theme.fonts.meta())
                                                .text_color(theme.text_muted)
                                                .child(f.display_name()),
                                        )
                                }))
                                .when(file_count > 3, |row| {
                                    row.child(
                                        div()
                                            .text_size(theme.fonts.meta())
                                            .text_color(theme.text_faint)
                                            .child(format!("+{} 文件", file_count - 3)),
                                    )
                                }),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(theme.fonts.meta())
                                    .text_color(theme.text_faint)
                                    .child(format!("{time_label} · {source_label}")),
                            )
                            .when(is_this_editing, |row| {
                                row.child(
                                    div()
                                        .text_size(theme.fonts.meta())
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.brand)
                                        .flex_shrink_0()
                                        .child("编辑中"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .pt(px(2.))
                            .border_t_1()
                            .border_color(theme.line)
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(("btn-scratchpad-send", ix))
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.brand.opacity(0.16))
                                    .border_1()
                                    .border_color(theme.brand.opacity(0.35))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.brand.opacity(0.24)))
                                    .active(|s| s.bg(theme.brand.opacity(0.32)))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.request_send_scratchpad_draft_to_composer(
                                            draft_id_send.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        svg()
                                            .path(IconName::ArrowUpRight.path())
                                            .size(px(14.))
                                            .text_color(theme.brand),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.fonts.caption())
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.brand)
                                            .child("送到主输入框"),
                                    ),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id(("btn-scratchpad-edit", ix))
                                    .h(px(30.))
                                    .px(px(8.))
                                    .rounded(theme.r_control)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .active(|s| s.bg(theme.active))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_edit_scratchpad_draft(
                                            draft_id_edit.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        svg()
                                            .path(IconName::Pencil.path())
                                            .size(px(14.))
                                            .text_color(theme.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.fonts.caption())
                                            .text_color(theme.text_muted)
                                            .child("编辑"),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("btn-scratchpad-delete", ix))
                                    .h(px(30.))
                                    .px(px(8.))
                                    .rounded(theme.r_control)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.bad.opacity(0.14)))
                                    .active(|s| s.bg(theme.bad.opacity(0.22)))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.delete_scratchpad_draft(
                                            draft_id_del.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        svg()
                                            .path(IconName::X.path())
                                            .size(px(14.))
                                            .text_color(theme.bad),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme.fonts.caption())
                                            .text_color(theme.bad)
                                            .child("删除"),
                                    ),
                            ),
                    ),
            );
        }
    }

    div()
        .id("right-panel-scratchpad-tab")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .flex_shrink_0()
                .px(px(14.))
                .pt(px(12.))
                .pb(px(6.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(scope_bar)
                .child(editor_card)
                .child(search_row),
        )
        .child(list_scroll)
        .into_any_element()
}

/// Renders the 3-way conflict confirmation modal when sending a scratchpad draft
/// into a non-empty main composer (`WO-138`).
pub fn render_scratchpad_conflict_modal(
    theme: &GpuiTheme,
    conflict: &ScratchpadSendConflictState,
    cx: &mut Context<WorkbenchShell>,
) -> AnyElement {
    let mut meta_parts = Vec::new();
    if conflict.composer_image_count > 0 {
        meta_parts.push(format!("{} 张图片", conflict.composer_image_count));
    }
    if conflict.composer_file_count > 0 {
        meta_parts.push(format!("{} 个文件", conflict.composer_file_count));
    }
    if conflict.composer_annotation_count > 0 {
        meta_parts.push(format!("{} 条批注", conflict.composer_annotation_count));
    }
    if conflict.composer_reference_count > 0 {
        meta_parts.push(format!("{} 条引用", conflict.composer_reference_count));
    }
    if conflict.composer_has_confirmed_slash {
        meta_parts.push("1 个已选指令".to_string());
    }
    let meta_summary = meta_parts.join(" · ");
    let annotation_note = if conflict.composer_annotation_count > 0 {
        Some(format!(
            "提示：主输入框含 {} 条批注，另存为草稿将保留正文与附件，批注不会存入草稿。",
            conflict.composer_annotation_count
        ))
    } else {
        None
    };

    div()
        .id("scratchpad-conflict-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(gpui::black().opacity(0.52))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.dismiss_scratchpad_send_conflict(cx);
            }),
        )
        .child(
            div()
                .id("scratchpad-conflict-modal-card")
                .w(px(460.))
                .max_w(px(480.))
                .p(px(18.))
                .rounded(px(12.))
                .bg(theme.floating)
                .border_1()
                .border_color(theme.line_strong)
                .shadow(theme.sh_overlay.clone())
                .flex()
                .flex_col()
                .gap(px(12.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            svg()
                                .path(IconName::CircleAlert.path())
                                .size(px(18.))
                                .flex_shrink_0()
                                .text_color(theme.caution),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.prose_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child("主输入框已有未发送内容"),
                        ),
                )
                .child(
                    div()
                        .text_size(theme.fonts.caption())
                        .text_color(theme.text_muted)
                        .child("将所选草稿送入主输入框会替换当前待发送内容，请选择处理方式："),
                )
                .child(
                    div()
                        .p(px(10.))
                        .rounded(theme.r_md)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(theme.fonts.meta())
                                .text_color(theme.text_faint)
                                .child("当前主输入框内容预览："),
                        )
                        .child(
                            div()
                                .text_size(theme.fonts.caption())
                                .text_color(theme.text)
                                .whitespace_normal()
                                .child(conflict.composer_text_preview.clone()),
                        )
                        .when(!meta_summary.is_empty(), |box_el| {
                            box_el.child(
                                div()
                                    .text_size(theme.fonts.meta())
                                    .text_color(theme.text_muted)
                                    .child(meta_summary),
                            )
                        })
                        .when_some(annotation_note, |box_el, note| {
                            box_el.child(
                                div()
                                    .text_size(theme.fonts.meta())
                                    .text_color(theme.caution)
                                    .whitespace_normal()
                                    .child(note),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("btn-scratchpad-conflict-save-replace")
                                .h(px(38.))
                                .w_full()
                                .rounded(theme.r_md)
                                .bg(theme.brand)
                                .cursor_pointer()
                                .shadow(theme.primary_button_metallic_shadow())
                                .hover(|s| s.bg(theme.brand_hover))
                                .active(|s| s.bg(theme.brand_press))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.resolve_scratchpad_send_conflict(
                                        ScratchpadConflictResolution::SaveCurrentAndReplace,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .text_size(theme.fonts.caption())
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.brand_fg)
                                        .child("保存当前内容为草稿并替换（推荐）"),
                                ),
                        )
                        .child(
                            div()
                                .id("btn-scratchpad-conflict-direct-replace")
                                .h(px(36.))
                                .w_full()
                                .rounded(theme.r_md)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.bad.opacity(0.14)))
                                .active(|s| s.bg(theme.bad.opacity(0.22)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.resolve_scratchpad_send_conflict(
                                        ScratchpadConflictResolution::DirectReplace,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .text_size(theme.fonts.caption())
                                        .text_color(theme.bad)
                                        .child("直接替换（丢弃当前输入框内容）"),
                                ),
                        )
                        .child(
                            div()
                                .id("btn-scratchpad-conflict-cancel")
                                .h(px(34.))
                                .w_full()
                                .rounded(theme.r_md)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dismiss_scratchpad_send_conflict(cx);
                                }))
                                .child(
                                    div()
                                        .text_size(theme.fonts.caption())
                                        .text_color(theme.text_muted)
                                        .child("取消 (Esc)"),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::right_panel::{FilesSubTab, ReviewSubTab, RightPanelRoute, SessionSubTab};
    use workbench_core::layout::{
        RIGHT_PANEL_HEADER_ICON_TEXT_MIN_WIDTH, RightPanelHeaderMode, RightPanelTab,
        right_panel_header_mode,
    };

    fn sample_img(id: &str, name: &str) -> ImageAttachment {
        ImageAttachment {
            id: id.to_string(),
            rel_path: format!("attachments/{id}.png"),
            mime_type: "image/png".to_string(),
            byte_len: 512,
            width: 120,
            height: 80,
            sha256: format!("sha-{id}"),
            file_name: Some(name.to_string()),
        }
    }

    fn sample_file(path: &str) -> FilePathAttachment {
        FilePathAttachment {
            path: path.to_string(),
            is_dir: false,
        }
    }

    fn sample_draft(id: &str, content: &str, imgs: Vec<ImageAttachment>, files: Vec<FilePathAttachment>) -> GlobalScratchpadDraft {
        GlobalScratchpadDraft {
            id: id.to_string(),
            content: content.to_string(),
            images: imgs,
            files,
            source_thread_title: Some("测试会话".to_string()),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn wo_138_right_panel_four_tab_routing_and_sub_segments() {
        // 4 permanent tabs: 3 session tabs │ 1 global scratchpad tab.
        assert_eq!(RightPanelTab::ALL.len(), 4);
        assert_eq!(
            RightPanelTab::SESSION_TABS,
            [
                RightPanelTab::Review,
                RightPanelTab::Files,
                RightPanelTab::Session,
            ]
        );
        assert!(!RightPanelTab::Review.is_global());
        assert!(!RightPanelTab::Files.is_global());
        assert!(!RightPanelTab::Session.is_global());
        assert!(RightPanelTab::Scratchpad.is_global());

        // All legacy sub-features map cleanly into sub-segments without hiding the top bar.
        assert_eq!(
            ReviewSubTab::ALL,
            [ReviewSubTab::Pending, ReviewSubTab::Diff, ReviewSubTab::Git]
        );
        assert_eq!(
            FilesSubTab::ALL,
            [FilesSubTab::Library, FilesSubTab::WorkspaceTree]
        );
        assert_eq!(
            SessionSubTab::ALL,
            [
                SessionSubTab::Context,
                SessionSubTab::Btw,
                SessionSubTab::Background,
            ]
        );

        for sub in ReviewSubTab::ALL {
            assert_eq!(RightPanelRoute::Review(sub).tab(), RightPanelTab::Review);
        }
        for sub in FilesSubTab::ALL {
            assert_eq!(RightPanelRoute::Files(sub).tab(), RightPanelTab::Files);
        }
        for sub in SessionSubTab::ALL {
            assert_eq!(RightPanelRoute::Session(sub).tab(), RightPanelTab::Session);
        }
        assert_eq!(
            RightPanelRoute::Scratchpad.tab(),
            RightPanelTab::Scratchpad
        );

        // Responsive header breakpoint reuses RIGHT_PANEL_HEADER_ICON_TEXT_MIN_WIDTH (410px).
        assert_eq!(RIGHT_PANEL_HEADER_ICON_TEXT_MIN_WIDTH, 410.0);
        assert_eq!(
            right_panel_header_mode(410.0),
            RightPanelHeaderMode::IconAndText
        );
        assert_eq!(
            right_panel_header_mode(409.0),
            RightPanelHeaderMode::CompactText
        );

        // Guardrail: right_panel/mod.rs no longer renders any hijacking `‹ 返回` subpage header.
        let rp_src = include_str!("mod.rs");
        let prod_src = rp_src.split("#[cfg(test)]").next().unwrap_or(rp_src);
        assert!(!prod_src.contains("render_subpage_header"));
        assert!(!prod_src.contains("btn-inspector-subpage-back"));
    }

    #[test]
    fn wo_138_scratchpad_send_conflict_detection_and_three_way_resolution() {
        let target = sample_draft(
            "d-target",
            "草稿正文内容",
            vec![sample_img("img-a", "shot.png")],
            vec![sample_file("crates/app/src/composer/mod.rs")],
        );

        // 1. Empty composer -> ApplyDirectly (no modal).
        let empty = ComposerContentSnapshot::default();
        assert!(empty.is_empty());
        assert_eq!(
            evaluate_send_draft_to_composer(&target, &empty),
            ScratchpadSendDecision::ApplyDirectly {
                draft: target.clone()
            }
        );

        // 2. Non-empty composer via text, image, file, annotation, reference, or confirmed slash
        //    must all trigger NeedsConfirmation.
        let non_empty_cases = vec![
            ComposerContentSnapshot {
                text: "已有文字".into(),
                ..Default::default()
            },
            ComposerContentSnapshot {
                images: vec![sample_img("img-c", "cur.png")],
                ..Default::default()
            },
            ComposerContentSnapshot {
                files: vec![sample_file("README.md")],
                ..Default::default()
            },
            ComposerContentSnapshot {
                annotation_count: 1,
                ..Default::default()
            },
            ComposerContentSnapshot {
                reference_count: 1,
                ..Default::default()
            },
            ComposerContentSnapshot {
                has_confirmed_slash: true,
                ..Default::default()
            },
        ];
        for snap in &non_empty_cases {
            assert!(!snap.is_empty());
            assert!(matches!(
                evaluate_send_draft_to_composer(&target, snap),
                ScratchpadSendDecision::NeedsConfirmation(_)
            ));
        }

        // 3. Cancel leaves drafts untouched.
        let mut drafts = vec![target.clone(), sample_draft("d-other", "其他草稿", vec![], vec![])];
        let cur_composer = ComposerContentSnapshot {
            text: "当前待发正文".into(),
            images: vec![sample_img("img-cur", "cur.png")],
            files: vec![sample_file("Cargo.toml")],
            annotation_count: 1,
            reference_count: 0,
            has_confirmed_slash: false,
        };
        let cancel_out = apply_scratchpad_conflict_resolution(
            &mut drafts,
            "d-target",
            &cur_composer,
            ScratchpadConflictResolution::Cancel,
            "d-saved".into(),
            Some("会话 A".into()),
            2_000,
        );
        assert!(cancel_out.is_none());
        assert_eq!(drafts.len(), 2);
        assert!(drafts.iter().any(|d| d.id == "d-target"));

        // 4. SaveCurrentAndReplace saves composer text+attachments to top and removes target draft.
        let save_replace = apply_scratchpad_conflict_resolution(
            &mut drafts,
            "d-target",
            &cur_composer,
            ScratchpadConflictResolution::SaveCurrentAndReplace,
            "d-saved".into(),
            Some("会话 A".into()),
            3_000,
        )
        .expect("save and replace outcome");
        assert_eq!(save_replace.applied_draft.id, "d-target");
        let saved = save_replace
            .saved_previous_draft
            .expect("previous composer saved as draft");
        assert_eq!(saved.id, "d-saved");
        assert_eq!(saved.content, "当前待发正文");
        assert_eq!(saved.images.len(), 1);
        assert_eq!(saved.files.len(), 1);
        assert_eq!(drafts[0].id, "d-saved");
        assert!(
            !drafts.iter().any(|d| d.id == "d-target"),
            "sent draft must be removed from scratchpad list"
        );

        // 5. DirectReplace discards current composer content and removes target draft.
        let direct = apply_scratchpad_conflict_resolution(
            &mut drafts,
            "d-other",
            &cur_composer,
            ScratchpadConflictResolution::DirectReplace,
            "d-unused".into(),
            None,
            4_000,
        )
        .expect("direct replace outcome");
        assert_eq!(direct.applied_draft.id, "d-other");
        assert!(direct.saved_previous_draft.is_none());
        assert!(!drafts.iter().any(|d| d.id == "d-other"));
        assert_eq!(drafts.len(), 1);
    }

    #[test]
    fn wo_138_composer_save_to_scratchpad_and_open_badge_count() {
        let mut drafts = Vec::new();
        let empty = ComposerContentSnapshot::default();
        assert!(
            save_composer_snapshot_as_draft(&mut drafts, &empty, "d-0".into(), None, 1_000)
                .is_none()
        );
        assert_eq!(format_scratchpad_badge_label(drafts.len()), None);

        let filled = ComposerContentSnapshot {
            text: "一键存入全局草稿".into(),
            images: vec![sample_img("img-1", "a.png")],
            files: vec![sample_file("src/main.rs")],
            annotation_count: 0,
            reference_count: 0,
            has_confirmed_slash: false,
        };
        let saved = save_composer_snapshot_as_draft(
            &mut drafts,
            &filled,
            "d-1".into(),
            Some("WO-138".into()),
            2_000,
        )
        .expect("should save non-empty composer snapshot");
        assert_eq!(saved.content, "一键存入全局草稿");
        assert_eq!(saved.images.len(), 1);
        assert_eq!(saved.files.len(), 1);
        assert_eq!(drafts.len(), 1);

        assert_eq!(
            format_scratchpad_badge_label(drafts.len()),
            Some("1".to_string())
        );
        assert_eq!(format_scratchpad_badge_label(99), Some("99".to_string()));
        assert_eq!(format_scratchpad_badge_label(100), Some("99+".to_string()));
    }
}

