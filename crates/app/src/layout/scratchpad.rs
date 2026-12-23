//! `WorkbenchShell` methods for the global cross-session Scratchpad (`WO-138`):
//! - SQLite persistence via `WorkbenchDb` (`global_scratchpad_drafts` table)
//! - Editor attachment picking, clipboard image/file paste, thumbnail preview
//! - Save / edit / delete global drafts
//! - Safe send-to-composer flow with empty-direct-fill vs 3-way conflict modal
//! - Bidirectional main composer "保存到草稿" & "打开草稿" actions

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, ImageFormat, PathPromptOptions,
    Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use workbench_core::layout::RightPanelTab;
use workbench_core::model::{
    FilePathAttachment, ImageAttachment, MAX_IMAGES_PER_MESSAGE, ingest_image_bytes,
    is_supported_image_file_extension,
};
use workbench_core::store::{GlobalScratchpadDraft, WorkbenchDb};

use crate::right_panel::{
    ComposerContentSnapshot, ScratchpadConflictResolution, ScratchpadPanelState,
    ScratchpadSendDecision, apply_scratchpad_conflict_resolution, evaluate_send_draft_to_composer,
    now_epoch_ms, save_composer_snapshot_as_draft,
};
use crate::theme::ToastTone;

use super::WorkbenchShell;

static SCRATCHPAD_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_scratchpad_draft_id() -> String {
    let seq = SCRATCHPAD_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("scratch-{}-{seq}", now_epoch_ms())
}

impl WorkbenchShell {
    pub(super) fn init_scratchpad_state(
        db_path: Option<&PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ScratchpadPanelState {
        let drafts = db_path
            .and_then(|p| WorkbenchDb::open(p).ok())
            .and_then(|db| db.list_global_scratchpad_drafts().ok())
            .unwrap_or_default();

        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("随手记下待发指令、截图或文件附件…（不会自动发送）")
                .auto_grow(3, 7)
                .submit_on_enter(false)
        });
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("筛选全局草稿…"));

        let sub_ta = cx.subscribe(&textarea, |_this, _ta, _event: &InputEvent, cx| {
            cx.notify();
        });
        let sub_search = cx.subscribe(&search_input, |_this, _inp, _event: &InputEvent, cx| {
            cx.notify();
        });

        ScratchpadPanelState {
            drafts,
            editing_draft_id: None,
            editor_images: Vec::new(),
            editor_files: Vec::new(),
            textarea,
            search_input,
            send_conflict: None,
            file_picker_task: None,
            _subscriptions: vec![sub_ta, sub_search],
        }
    }

    fn persist_scratchpad_upsert(&self, draft: &GlobalScratchpadDraft) {
        let Some(ref path) = self.db_path else {
            return;
        };
        if let Ok(db) = WorkbenchDb::open(path) {
            let _ = db.upsert_global_scratchpad_draft(draft);
        }
    }

    fn persist_scratchpad_delete(&self, id: &str) {
        let Some(ref path) = self.db_path else {
            return;
        };
        if let Ok(db) = WorkbenchDb::open(path) {
            let _ = db.delete_global_scratchpad_draft(id);
        }
    }

    fn current_source_thread_title(&self) -> Option<String> {
        self.store
            .active_display_thread()
            .map(|t| t.title.clone())
            .filter(|t| !t.trim().is_empty())
    }

    /// Opens the right panel and switches directly to the global `草稿纸` tab.
    /// If already open on `草稿纸`, focuses the scratchpad editor textarea.
    pub fn open_or_toggle_scratchpad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vw = f32::from(window.viewport_size().width);
        let visible = self.layout.metrics(vw, 900.0).right_panel_visible;
        if visible && self.right_panel_tab == RightPanelTab::Scratchpad {
            self.scratchpad.textarea.update(cx, |ta, cx| {
                ta.focus(window, cx);
            });
            cx.notify();
            return;
        }
        self.select_right_tab(RightPanelTab::Scratchpad, window, cx);
        self.scratchpad.textarea.update(cx, |ta, cx| {
            ta.focus(window, cx);
        });
        cx.notify();
    }

    /// Snapshots the active main composer's pending content for conflict detection or saving.
    pub(crate) fn capture_composer_content_snapshot(
        &self,
        cx: &gpui::App,
    ) -> ComposerContentSnapshot {
        let active_key = self.store.active_composer_draft_key();
        let text = self.composer_textarea.read(cx).value().to_string();
        let images = self.store.draft_images_for(active_key.as_deref()).to_vec();
        let files = self.store.draft_files_for(active_key.as_deref()).to_vec();
        let annotation_count = self
            .store
            .draft_annotations_for(active_key.as_deref())
            .len();
        let reference_count = self
            .store
            .draft_references_for(active_key.as_deref())
            .len();
        let has_confirmed_slash = self.active_confirmed_slash_command().is_some();
        ComposerContentSnapshot {
            text,
            images,
            files,
            annotation_count,
            reference_count,
            has_confirmed_slash,
        }
    }

    /// Main composer "保存到草稿" button handler: saves current text + attachments as a new
    /// global scratchpad draft, clears the main composer's text + attachments, and shows a Toast.
    pub fn save_main_composer_to_scratchpad(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_textarea.read(cx).is_composing() {
            return;
        }
        let snapshot = self.capture_composer_content_snapshot(cx);
        if !snapshot.has_savable_draft_content() {
            self.show_toast(ToastTone::Info, "主输入框为空，暂无可保存内容", cx);
            return;
        }
        let now_ms = now_epoch_ms();
        let source_title = self.current_source_thread_title();
        let new_id = next_scratchpad_draft_id();
        if let Some(saved) = save_composer_snapshot_as_draft(
            &mut self.scratchpad.drafts,
            &snapshot,
            new_id,
            source_title,
            now_ms,
        ) {
            self.persist_scratchpad_upsert(&saved);
            self.replace_main_composer_pending_content(
                String::new(),
                Vec::new(),
                Vec::new(),
                false,
                window,
                cx,
            );
            self.show_toast(ToastTone::Success, "已保存到全局草稿纸", cx);
            cx.notify();
        }
    }

    /// Saves the scratchpad editor as a new draft (at top) or updates the draft currently being edited.
    pub fn save_scratchpad_editor_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scratchpad.textarea.read(cx).is_composing() {
            return;
        }
        let content = self.scratchpad.textarea.read(cx).value().to_string();
        let images = self.scratchpad.editor_images.clone();
        let files = self.scratchpad.editor_files.clone();
        if content.trim().is_empty() && images.is_empty() && files.is_empty() {
            return;
        }

        let now_ms = now_epoch_ms();
        let updated_draft = if let Some(editing_id) = self.scratchpad.editing_draft_id.take() {
            let existing = self
                .scratchpad
                .drafts
                .iter()
                .position(|d| d.id == editing_id)
                .map(|pos| self.scratchpad.drafts.remove(pos));
            let created_at_ms = existing.as_ref().map_or(now_ms, |d| d.created_at_ms);
            let source_thread_title = existing
                .and_then(|d| d.source_thread_title)
                .or_else(|| self.current_source_thread_title());
            let draft = GlobalScratchpadDraft {
                id: editing_id,
                content,
                images,
                files,
                source_thread_title,
                created_at_ms,
                updated_at_ms: now_ms,
            };
            self.scratchpad.drafts.insert(0, draft.clone());
            self.show_toast(ToastTone::Success, "已更新全局草稿", cx);
            draft
        } else {
            let draft = GlobalScratchpadDraft {
                id: next_scratchpad_draft_id(),
                content,
                images,
                files,
                source_thread_title: self.current_source_thread_title(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            self.scratchpad.drafts.insert(0, draft.clone());
            self.show_toast(ToastTone::Success, "已保存到全局草稿", cx);
            draft
        };

        self.persist_scratchpad_upsert(&updated_draft);
        self.clear_scratchpad_editor_inner(window, cx);
        cx.notify();
    }

    pub fn begin_edit_scratchpad_draft(
        &mut self,
        draft_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self
            .scratchpad
            .drafts
            .iter()
            .find(|d| d.id == draft_id)
            .cloned()
        else {
            return;
        };
        self.scratchpad.editing_draft_id = Some(draft.id);
        self.scratchpad.editor_images = draft.images;
        self.scratchpad.editor_files = draft.files;
        self.scratchpad.textarea.update(cx, |ta, cx| {
            ta.set_value(draft.content, window, cx);
            ta.focus(window, cx);
        });
        cx.notify();
    }

    pub fn cancel_scratchpad_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scratchpad.editing_draft_id = None;
        self.clear_scratchpad_editor_inner(window, cx);
        cx.notify();
    }

    pub fn clear_scratchpad_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_scratchpad_editor_inner(window, cx);
        cx.notify();
    }

    fn clear_scratchpad_editor_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scratchpad.editor_images.clear();
        self.scratchpad.editor_files.clear();
        self.scratchpad.textarea.update(cx, |ta, cx| {
            ta.set_value(String::new(), window, cx);
        });
    }

    pub fn delete_scratchpad_draft(
        &mut self,
        draft_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pos) = self.scratchpad.drafts.iter().position(|d| d.id == draft_id) {
            self.scratchpad.drafts.remove(pos);
            self.persist_scratchpad_delete(&draft_id);
            if self.scratchpad.editing_draft_id.as_deref() == Some(draft_id.as_str()) {
                self.scratchpad.editing_draft_id = None;
                self.clear_scratchpad_editor_inner(window, cx);
            }
            if self
                .scratchpad
                .send_conflict
                .as_ref()
                .is_some_and(|c| c.draft_id == draft_id)
            {
                self.scratchpad.send_conflict = None;
            }
            self.show_toast(ToastTone::Info, "已删除草稿", cx);
            cx.notify();
        }
    }

    pub fn remove_scratchpad_editor_image(&mut self, image_id: String, cx: &mut Context<Self>) {
        self.scratchpad.editor_images.retain(|i| i.id != image_id);
        cx.notify();
    }

    pub fn remove_scratchpad_editor_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.scratchpad
            .editor_files
            .retain(|f| !FilePathAttachment::matches_path_str(&f.path, &path));
        cx.notify();
    }

    pub fn preview_scratchpad_image(
        &mut self,
        att: ImageAttachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preview_draft_image(att, window, cx);
    }

    pub fn open_scratchpad_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要添加到草稿纸的图片或文件".into()),
        });
        let task = cx.spawn_in(window, async move |weak, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.ingest_paths_into_scratchpad_editor(&paths, cx);
            });
        });
        self.scratchpad.file_picker_task = Some(task);
    }

    fn ingest_paths_into_scratchpad_editor(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let now_ms = now_epoch_ms();
        let mut added = 0usize;
        for path in paths {
            if path.is_file() && is_supported_image_file_extension(path) {
                if self.scratchpad.editor_images.len() >= MAX_IMAGES_PER_MESSAGE {
                    self.show_toast(
                        ToastTone::Error,
                        format!("单条草稿最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"),
                        cx,
                    );
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string);
                if let Ok(bytes) = std::fs::read(path)
                    && let Ok(att) = ingest_image_bytes(
                        &self.attachments_dir,
                        &bytes,
                        None,
                        name.as_deref(),
                        now_ms,
                    )
                {
                    self.scratchpad.editor_images.push(att);
                    added += 1;
                }
            } else if let Some(file_att) = FilePathAttachment::from_path(path)
                && !self
                    .scratchpad
                    .editor_files
                    .iter()
                    .any(|existing| existing.matches_same_path(&file_att))
            {
                self.scratchpad.editor_files.push(file_att);
                added += 1;
            }
        }
        if added > 0 {
            cx.notify();
        }
    }

    pub(crate) fn paste_clipboard_item_into_scratchpad(
        &mut self,
        clip: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.scratchpad.textarea.read(cx).is_composing() {
            return false;
        }
        let mut clipboard_images: Vec<(Vec<u8>, Option<&'static str>, Option<String>)> = Vec::new();
        let mut external_paths: Vec<PathBuf> = Vec::new();
        for entry in clip.entries() {
            match entry {
                ClipboardEntry::Image(img) => {
                    let mime = match img.format {
                        ImageFormat::Png => Some("image/png"),
                        ImageFormat::Jpeg => Some("image/jpeg"),
                        ImageFormat::Webp => Some("image/webp"),
                        ImageFormat::Gif => Some("image/gif"),
                        ImageFormat::Bmp => Some("image/bmp"),
                        _ => None,
                    };
                    clipboard_images.push((img.bytes.clone(), mime, None));
                }
                ClipboardEntry::ExternalPaths(ext) => {
                    external_paths.extend(ext.paths().iter().cloned());
                }
                _ => {}
            }
        }
        if clipboard_images.is_empty() && external_paths.is_empty() {
            return false;
        }
        let now_ms = now_epoch_ms();
        for (raw_bytes, mime_hint, file_name) in clipboard_images {
            if self.scratchpad.editor_images.len() >= MAX_IMAGES_PER_MESSAGE {
                self.show_toast(
                    ToastTone::Error,
                    format!("单条草稿最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"),
                    cx,
                );
                break;
            }
            if let Ok(att) = ingest_image_bytes(
                &self.attachments_dir,
                &raw_bytes,
                mime_hint,
                file_name.as_deref(),
                now_ms,
            ) {
                self.scratchpad.editor_images.push(att);
            }
        }
        if !external_paths.is_empty() {
            self.ingest_paths_into_scratchpad_editor(&external_paths, cx);
        }
        cx.notify();
        true
    }

    /// Triggered when user clicks "送到主输入框" on a scratchpad draft card.
    pub fn request_send_scratchpad_draft_to_composer(
        &mut self,
        draft_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self
            .scratchpad
            .drafts
            .iter()
            .find(|d| d.id == draft_id)
            .cloned()
        else {
            return;
        };
        let composer = self.capture_composer_content_snapshot(cx);
        match evaluate_send_draft_to_composer(&draft, &composer) {
            ScratchpadSendDecision::ApplyDirectly { draft } => {
                if let Some(pos) = self.scratchpad.drafts.iter().position(|d| d.id == draft.id) {
                    self.scratchpad.drafts.remove(pos);
                    self.persist_scratchpad_delete(&draft.id);
                }
                if self.scratchpad.editing_draft_id.as_deref() == Some(draft.id.as_str()) {
                    self.scratchpad.editing_draft_id = None;
                    self.clear_scratchpad_editor_inner(window, cx);
                }
                self.apply_scratchpad_draft_into_main_composer(draft, window, cx);
                self.show_toast(
                    ToastTone::Success,
                    "已送入主输入框（待手动发送），草稿已从列表移除",
                    cx,
                );
            }
            ScratchpadSendDecision::NeedsConfirmation(conflict) => {
                self.capture_overlay_restore_focus(window, cx);
                self.scratchpad.send_conflict = Some(conflict);
                cx.notify();
            }
        }
    }

    pub fn dismiss_scratchpad_send_conflict(&mut self, cx: &mut Context<Self>) {
        if self.scratchpad.send_conflict.take().is_some() {
            cx.notify();
        }
    }

    pub fn resolve_scratchpad_send_conflict(
        &mut self,
        resolution: ScratchpadConflictResolution,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conflict) = self.scratchpad.send_conflict.take() else {
            return;
        };
        if resolution == ScratchpadConflictResolution::Cancel {
            cx.notify();
            return;
        }
        let composer = self.capture_composer_content_snapshot(cx);
        let now_ms = now_epoch_ms();
        let source_title = self.current_source_thread_title();
        let new_saved_id = next_scratchpad_draft_id();
        let Some(outcome) = apply_scratchpad_conflict_resolution(
            &mut self.scratchpad.drafts,
            &conflict.draft_id,
            &composer,
            resolution,
            new_saved_id,
            source_title,
            now_ms,
        ) else {
            cx.notify();
            return;
        };
        if let Some(ref saved_prev) = outcome.saved_previous_draft {
            self.persist_scratchpad_upsert(saved_prev);
        }
        self.persist_scratchpad_delete(&outcome.applied_draft.id);
        if self.scratchpad.editing_draft_id.as_deref() == Some(outcome.applied_draft.id.as_str()) {
            self.scratchpad.editing_draft_id = None;
            self.clear_scratchpad_editor_inner(window, cx);
        }
        self.apply_scratchpad_draft_into_main_composer(outcome.applied_draft, window, cx);
        let msg = if outcome.saved_previous_draft.is_some() {
            "已将原输入存为草稿，并替换为所选草稿"
        } else {
            "已直接替换主输入框内容"
        };
        self.show_toast(ToastTone::Success, msg, cx);
        cx.notify();
    }

    /// Fills the main composer pending area with `draft` (never auto-submits) and focuses it.
    fn apply_scratchpad_draft_into_main_composer(
        &mut self,
        draft: GlobalScratchpadDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_main_composer_pending_content(
            draft.content,
            draft.images,
            draft.files,
            true,
            window,
            cx,
        );
    }

    fn replace_main_composer_pending_content(
        &mut self,
        text: String,
        images: Vec<ImageAttachment>,
        files: Vec<FilePathAttachment>,
        clear_annotations_and_refs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_key = self.store.active_composer_draft_key();

        // Remove existing draft images & files.
        let old_image_ids: Vec<String> = self
            .store
            .draft_images_for(active_key.as_deref())
            .iter()
            .map(|i| i.id.clone())
            .collect();
        for id in old_image_ids {
            let _ = self.store.remove_draft_image(active_key.as_deref(), &id);
        }
        let old_file_paths: Vec<String> = self
            .store
            .draft_files_for(active_key.as_deref())
            .iter()
            .map(|f| f.path.clone())
            .collect();
        for path in old_file_paths {
            let _ = self.store.remove_draft_file(active_key.as_deref(), &path);
        }

        if clear_annotations_and_refs {
            let old_ann_ids: Vec<String> = self
                .store
                .draft_annotations_for(active_key.as_deref())
                .iter()
                .map(|a| a.id.clone())
                .collect();
            for id in old_ann_ids {
                let _ = self
                    .store
                    .remove_draft_annotation(active_key.as_deref(), &id);
            }
            let old_ref_uris: Vec<String> = self
                .store
                .draft_references_for(active_key.as_deref())
                .iter()
                .map(|r| r.uri.clone())
                .collect();
            for uri in old_ref_uris {
                let _ = self
                    .store
                    .remove_draft_reference(active_key.as_deref(), &uri);
            }
            self.confirmed_slash_commands.remove(&active_key);
        }

        // Attach new images & files.
        for img in images {
            let _ = self.store.attach_draft_image(active_key.as_deref(), img);
        }
        for file in files {
            let _ = self.store.attach_draft_file(active_key.as_deref(), file);
        }

        // Update composer textarea & store text, and focus main composer without sending.
        let payload = self.store.set_draft_text(active_key.as_deref(), text.clone());
        self.composer_textarea.update(cx, |ta, cx| {
            ta.set_value(text, window, cx);
            ta.focus(window, cx);
        });
        if self.core_handle.is_some() {
            self.schedule_draft_save(payload, cx);
        }
        cx.notify();
    }
}
