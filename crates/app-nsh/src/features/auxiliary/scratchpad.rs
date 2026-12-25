//! Global cross-session Scratchpad (`WO-212`, 1:1 parity with `WO-138` + independent persistence
//! & external disk-conflict resolution):
//! - Globally shared across all workspaces and threads, strictly without model / thinking /
//!   execution-mode controls.
//! - Multi-note management: create, switch, inline rename, delete, search/filter, real-time edit
//!   with debounced atomic disk flush (`scratchpad_notes.json`), plus one-time SQLite migration
//!   from `global_scratchpad_drafts` when available.
//! - External disk modification conflict detection: computes a deterministic file fingerprint
//!   (`byte_len`, `mtime_nanos`, `sha256`) on every load/save; if another process/editor modifies
//!   the file while local unsaved edits exist, blocks silent overwrite and presents explicit
//!   two-way resolution (`保留本地` / `重新加载磁盘`).
//! - Safe send / quote to main composer: resolves explicit [`DraftTarget`] and emits
//!   `UiIntent::MutateDraft` (never auto-submits); when the main composer already contains text,
//!   attachments, annotations, or references, opens the 3-way conflict confirmation modal
//!   (`保存当前内容为草稿并替换` / `直接替换` / `取消 (Esc)`) synced with `overlays.scratchpad_conflict_open`.
//! - Typography invariant: all UI text, badges, titles, inputs, and buttons stay `>= px(15.)`.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::model::{
    DraftAnnotation, FilePathAttachment, ImageAttachment, MAX_IMAGES_PER_MESSAGE,
    attachments_dir_for_db_path, ingest_image_bytes, is_supported_image_file_extension, sha256_hex,
};
use workbench_core::store::{GlobalScratchpadDraft, WorkbenchDb};

use crate::config::default_sqlite_db_path;
use crate::contracts::ports::SYNTHETIC_QUOTE_SCRATCHPAD_NOTE;
use crate::contracts::{DraftMutation, DraftTarget, FeatureCtx, UiIntent};
use crate::runtime::bootstrap_snapshot;
use crate::store::UiStore;
use crate::theme::{NshTheme, ToastTone, current_theme};

use super::btw::{BtwOwnerScope, show_aux_toast};

/// Default debounce delay (milliseconds) before flushing real-time Scratchpad edits to disk.
pub const SCRATCHPAD_SAVE_DEBOUNCE_MS: u64 = 450;

/// Synthetic `DraftAnnotation::target_item_id` when citing a scratchpad note into a thread draft (`P1-02`).
pub const SCRATCHPAD_QUOTE_TARGET_ID: &str = SYNTHETIC_QUOTE_SCRATCHPAD_NOTE;

/// Hard minimum UI font size floor (`>= 15px`) enforced across all Scratchpad UI controls.
pub const SCRATCHPAD_MIN_UI_FONT_PX: f32 = 15.0;

/// Default filename for the independent JSON scratchpad store sibling to `workbench.db`.
pub const SCRATCHPAD_STORE_FILENAME: &str = "scratchpad_notes.json";

static SCRATCHPAD_ID_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_scratchpad_draft_id() -> String {
    let seq = SCRATCHPAD_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("scratch-{}-{seq}", now_epoch_ms())
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Deterministic on-disk fingerprint used to detect external modifications before overwriting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskFingerprint {
    pub byte_len: u64,
    pub mtime_nanos: Option<u128>,
    pub content_sha256: String,
}

impl DiskFingerprint {
    pub fn from_bytes(bytes: &[u8], mtime_nanos: Option<u128>) -> Self {
        Self {
            byte_len: bytes.len() as u64,
            mtime_nanos,
            content_sha256: sha256_hex(bytes),
        }
    }

    pub fn matches_content(&self, other: &Self) -> bool {
        self.byte_len == other.byte_len && self.content_sha256 == other.content_sha256
    }
}

/// One globally shared scratchpad note (extends [`GlobalScratchpadDraft`] with an explicit title).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadNote {
    pub id: String,
    pub title: String,
    pub content: String,
    pub images: Vec<ImageAttachment>,
    pub files: Vec<FilePathAttachment>,
    pub source_thread_title: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ScratchpadNote {
    pub fn new(id: impl Into<String>, title: impl Into<String>, now_ms: i64) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            content: String::new(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        }
    }

    pub fn from_global_draft(draft: GlobalScratchpadDraft) -> Self {
        let title = derive_note_title(&draft.content, draft.source_thread_title.as_deref());
        Self {
            id: draft.id,
            title,
            content: draft.content,
            images: draft.images,
            files: draft.files,
            source_thread_title: draft.source_thread_title,
            created_at_ms: draft.created_at_ms,
            updated_at_ms: draft.updated_at_ms,
        }
    }

    pub fn to_global_draft(&self) -> GlobalScratchpadDraft {
        GlobalScratchpadDraft {
            id: self.id.clone(),
            content: self.content.clone(),
            images: self.images.clone(),
            files: self.files.clone(),
            source_thread_title: self.source_thread_title.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.content.trim().is_empty() && self.images.is_empty() && self.files.is_empty()
    }

    pub fn attachment_count(&self) -> usize {
        self.images.len() + self.files.len()
    }

    pub fn display_title(&self) -> String {
        let trimmed = self.title.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            derive_note_title(&self.content, self.source_thread_title.as_deref())
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.title.to_ascii_lowercase().contains(&q) {
            return true;
        }
        self.to_global_draft().matches_query(&q)
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("id".to_owned(), serde_json::Value::String(self.id.clone()));
        map.insert(
            "title".to_owned(),
            serde_json::Value::String(self.title.clone()),
        );
        map.insert(
            "content".to_owned(),
            serde_json::Value::String(self.content.clone()),
        );
        map.insert(
            "images".to_owned(),
            serde_json::to_value(&self.images).unwrap_or(serde_json::Value::Array(Vec::new())),
        );
        map.insert(
            "files".to_owned(),
            serde_json::to_value(&self.files).unwrap_or(serde_json::Value::Array(Vec::new())),
        );
        if let Some(ref src) = self.source_thread_title {
            map.insert(
                "source_thread_title".to_owned(),
                serde_json::Value::String(src.clone()),
            );
        } else {
            map.insert("source_thread_title".to_owned(), serde_json::Value::Null);
        }
        map.insert(
            "created_at_ms".to_owned(),
            serde_json::Value::Number(self.created_at_ms.into()),
        );
        map.insert(
            "updated_at_ms".to_owned(),
            serde_json::Value::Number(self.updated_at_ms.into()),
        );
        serde_json::Value::Object(map)
    }

    pub fn from_json_value(value: &serde_json::Value) -> Option<Self> {
        let obj = value.as_object()?;
        let id = obj.get("id")?.as_str()?.trim().to_owned();
        if id.is_empty() {
            return None;
        }
        let content = obj
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let source_thread_title = obj
            .get("source_thread_title")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| derive_note_title(&content, source_thread_title.as_deref()));
        let images = obj
            .get("images")
            .and_then(|v| serde_json::from_value::<Vec<ImageAttachment>>(v.clone()).ok())
            .unwrap_or_default();
        let files = obj
            .get("files")
            .and_then(|v| serde_json::from_value::<Vec<FilePathAttachment>>(v.clone()).ok())
            .unwrap_or_default();
        let created_at_ms = obj
            .get("created_at_ms")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let updated_at_ms = obj
            .get("updated_at_ms")
            .and_then(|v| v.as_i64())
            .unwrap_or(created_at_ms);
        Some(Self {
            id,
            title,
            content,
            images,
            files,
            source_thread_title,
            created_at_ms,
            updated_at_ms,
        })
    }
}

fn derive_note_title(content: &str, source_thread_title: Option<&str>) -> String {
    if let Some(first_line) = content.lines().map(str::trim).find(|l| !l.is_empty()) {
        return truncate_chars_ellipsis(first_line, 24);
    }
    if let Some(src) = source_thread_title.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("草稿 · {}", truncate_chars_ellipsis(src, 16));
    }
    "未命名草稿".to_owned()
}

/// Serialized envelope stored in `scratchpad_notes.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScratchpadDiskSnapshot {
    pub active_note_id: Option<String>,
    pub notes: Vec<ScratchpadNote>,
}

impl ScratchpadDiskSnapshot {
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, String> {
        let mut root = serde_json::Map::new();
        root.insert("version".to_owned(), serde_json::Value::Number(1u64.into()));
        root.insert(
            "active_note_id".to_owned(),
            match &self.active_note_id {
                Some(id) => serde_json::Value::String(id.clone()),
                None => serde_json::Value::Null,
            },
        );
        root.insert(
            "notes".to_owned(),
            serde_json::Value::Array(
                self.notes
                    .iter()
                    .map(ScratchpadNote::to_json_value)
                    .collect(),
            ),
        );
        serde_json::to_vec_pretty(&serde_json::Value::Object(root))
            .map_err(|e| format!("序列化草稿纸失败：{e}"))
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        let val: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| format!("解析草稿纸 JSON 失败：{e}"))?;
        let obj = val
            .as_object()
            .ok_or_else(|| "草稿纸文件顶层必须为 JSON 对象".to_owned())?;
        let active_note_id = obj
            .get("active_note_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut notes = Vec::new();
        if let Some(arr) = obj.get("notes").and_then(|v| v.as_array()) {
            for entry in arr {
                if let Some(note) = ScratchpadNote::from_json_value(entry) {
                    notes.push(note);
                }
            }
        }
        Ok(Self {
            active_note_id,
            notes,
        })
    }
}

/// Disk-read payload pairing parsed [`ScratchpadDiskSnapshot`] with its [`DiskFingerprint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedScratchpadDisk {
    pub snapshot: ScratchpadDiskSnapshot,
    pub fingerprint: DiskFingerprint,
}

/// Independent filesystem persistence backend for Scratchpad notes (with atomic writes and
/// external modification fingerprinting).
#[derive(Debug, Clone)]
pub struct ScratchpadPersistence {
    pub file_path: Option<PathBuf>,
    pub sqlite_db_path: Option<PathBuf>,
    pub attachments_dir: PathBuf,
}

impl ScratchpadPersistence {
    /// Resolves persistence paths from the active bootstrap snapshot (or user data directory).
    pub fn from_runtime_defaults() -> Self {
        let db_path = bootstrap_snapshot()
            .and_then(|s| s.db_path)
            .or_else(|| Some(default_sqlite_db_path()));
        let (file_path, attachments_dir) = if let Some(ref db) = db_path {
            let parent = db
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(std::env::temp_dir);
            (
                Some(parent.join(SCRATCHPAD_STORE_FILENAME)),
                attachments_dir_for_db_path(db),
            )
        } else {
            let dir = std::env::temp_dir().join("gpui-harness-workbench");
            (
                Some(dir.join(SCRATCHPAD_STORE_FILENAME)),
                dir.join("attachments"),
            )
        };
        Self {
            file_path,
            sqlite_db_path: db_path,
            attachments_dir,
        }
    }

    /// Creates an isolated persistence backend bound to an explicit file path (for tests/custom dirs).
    pub fn with_file_path(path: PathBuf) -> Self {
        let attachments_dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("attachments");
        Self {
            file_path: Some(path),
            sqlite_db_path: None,
            attachments_dir,
        }
    }

    /// Pure in-memory persistence (no filesystem writes).
    pub fn in_memory() -> Self {
        Self {
            file_path: None,
            sqlite_db_path: None,
            attachments_dir: std::env::temp_dir().join("sb-scratchpad-mem-attachments"),
        }
    }

    /// Reads the current on-disk file and its [`DiskFingerprint`]. Returns `Ok(None)` if no file exists.
    pub fn read_disk(&self) -> Result<Option<LoadedScratchpadDisk>, String> {
        let Some(ref path) = self.file_path else {
            return Ok(None);
        };
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(path).map_err(|e| format!("读取草稿纸文件失败：{e}"))?;
        let mtime_nanos = std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        let fingerprint = DiskFingerprint::from_bytes(&bytes, mtime_nanos);
        let snapshot = ScratchpadDiskSnapshot::from_json_bytes(&bytes)?;
        Ok(Some(LoadedScratchpadDisk {
            snapshot,
            fingerprint,
        }))
    }

    /// Loads initial notes from the independent JSON file, falling back to one-time import from
    /// SQLite `global_scratchpad_drafts` when the JSON file does not exist yet.
    pub fn load_initial(&self) -> Result<Option<LoadedScratchpadDisk>, String> {
        if let Some(loaded) = self.read_disk()? {
            return Ok(Some(loaded));
        }
        let Some(ref db_path) = self.sqlite_db_path else {
            return Ok(None);
        };
        if !db_path.is_file() {
            return Ok(None);
        }
        let Ok(db) = WorkbenchDb::open(db_path) else {
            return Ok(None);
        };
        let Ok(legacy) = db.list_global_scratchpad_drafts() else {
            return Ok(None);
        };
        if legacy.is_empty() {
            return Ok(None);
        }
        let notes: Vec<ScratchpadNote> = legacy
            .into_iter()
            .map(ScratchpadNote::from_global_draft)
            .collect();
        let active_note_id = notes.first().map(|n| n.id.clone());
        let snapshot = ScratchpadDiskSnapshot {
            active_note_id,
            notes,
        };
        let fp = self.write_disk_atomic(&snapshot)?;
        Ok(Some(LoadedScratchpadDisk {
            snapshot,
            fingerprint: fp,
        }))
    }

    /// Atomically writes `snapshot` to disk via a sibling temporary file and returns the new
    /// [`DiskFingerprint`].
    pub fn write_disk_atomic(
        &self,
        snapshot: &ScratchpadDiskSnapshot,
    ) -> Result<DiskFingerprint, String> {
        let Some(ref path) = self.file_path else {
            let bytes = snapshot.to_json_bytes()?;
            return Ok(DiskFingerprint::from_bytes(&bytes, None));
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建草稿纸目录失败：{e}"))?;
        }
        let bytes = snapshot.to_json_bytes()?;
        let tmp_name = format!(
            ".{}.tmp-{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("scratchpad"),
            now_epoch_ms()
        );
        let tmp_path = path.with_file_name(tmp_name);
        std::fs::write(&tmp_path, &bytes).map_err(|e| format!("写入草稿纸临时文件失败：{e}"))?;
        if let Err(_rename_err) = std::fs::rename(&tmp_path, path) {
            // Windows rename fails when target exists; replace explicitly.
            std::fs::write(path, &bytes).map_err(|e| format!("落盘草稿纸文件失败：{e}"))?;
            let _ = std::fs::remove_file(&tmp_path);
        }
        let mtime_nanos = std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        Ok(DiskFingerprint::from_bytes(&bytes, mtime_nanos))
    }

    /// Best-effort mirror upsert into SQLite `global_scratchpad_drafts` when a DB file is present.
    pub fn mirror_sqlite_upsert(&self, note: &ScratchpadNote) {
        let Some(ref db_path) = self.sqlite_db_path else {
            return;
        };
        if let Ok(db) = WorkbenchDb::open(db_path) {
            let _ = db.upsert_global_scratchpad_draft(&note.to_global_draft());
        }
    }

    /// Best-effort mirror delete from SQLite `global_scratchpad_drafts` when a DB file is present.
    pub fn mirror_sqlite_delete(&self, id: &str) {
        let Some(ref db_path) = self.sqlite_db_path else {
            return;
        };
        if let Ok(db) = WorkbenchDb::open(db_path) {
            let _ = db.delete_global_scratchpad_draft(id);
        }
    }
}

/// Detected external disk modification while local unsaved edits are pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadExternalConflict {
    pub disk_snapshot: ScratchpadDiskSnapshot,
    pub disk_fingerprint: DiskFingerprint,
    pub detected_at_ms: i64,
    pub summary: String,
}

/// Explicit user decision for an external disk modification conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchpadExternalConflictAction {
    /// Keep local edits and explicitly overwrite disk with the local snapshot.
    KeepLocal,
    /// Discard local unsaved edits and reload the latest snapshot from disk.
    ReloadFromDisk,
}

/// Outcome of attempting to flush pending Scratchpad edits to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScratchpadFlushOutcome {
    /// Nothing was dirty or debounce deadline has not elapsed yet.
    NotDue,
    /// Successfully written to disk.
    Saved { revision: u64, write_count: u64 },
    /// Disk changed externally while local edits were dirty; blocked overwrite and raised conflict.
    ExternalConflictDetected,
    /// Disk I/O or serialization failed.
    Error(String),
}

/// Resolves the canonical `draft_key` string for `target` matching `208`'s `ComposerState` maps (`P1-11`).
pub fn draft_key_for_target(ui: &UiStore, target: &DraftTarget) -> String {
    match target {
        DraftTarget::Current => ui
            .model
            .borrow()
            .active_composer_draft_key()
            .unwrap_or_default(),
        DraftTarget::LocalNewThread => String::new(),
        DraftTarget::Thread(owner) => owner.clone(),
    }
}

/// Snapshot of a main composer target's pending content used for conflict detection and safe
/// replacement (`WO-138`, `R-212` P1-1 / P2-3, `P1-11`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposerContentSnapshot {
    pub text: String,
    pub images: Vec<ImageAttachment>,
    pub files: Vec<FilePathAttachment>,
    pub annotation_ids: Vec<String>,
    pub reference_uris: Vec<String>,
    pub annotation_count: usize,
    pub reference_count: usize,
    pub has_confirmed_slash: bool,
    pub confirmed_slash_label: Option<String>,
    pub has_config_override: bool,
}

impl ComposerContentSnapshot {
    /// Returns `true` only when the main composer has no text, attachments, annotations,
    /// references, or confirmed slash command.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.images.is_empty()
            && self.files.is_empty()
            && self.annotation_count == 0
            && self.annotation_ids.is_empty()
            && self.reference_count == 0
            && self.reference_uris.is_empty()
            && !self.has_confirmed_slash
    }

    pub fn has_savable_draft_content(&self) -> bool {
        !self.text.trim().is_empty() || !self.images.is_empty() || !self.files.is_empty()
    }

    /// Returns `true` when the composer contains confirmed slash commands, annotations, or
    /// references that cannot be persisted into Scratchpad's note schema (`P1-11`).
    pub fn has_non_persistable_items(&self) -> bool {
        self.has_confirmed_slash || self.annotation_count > 0 || self.reference_count > 0
    }

    pub fn text_preview(&self) -> String {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            "（无正文文本）".to_string()
        } else {
            truncate_chars_ellipsis(trimmed, 120)
        }
    }

    /// Captures pending composer content for an explicit [`DraftTarget`] including live confirmed
    /// slash commands & config overrides via `208`'s `ComposerDraftBridgePort` (`P2-3`, `P1-11`).
    pub fn capture_for_target(ui: &UiStore, target: &DraftTarget) -> Self {
        let (draft_key, text, images, files, annotation_ids, reference_uris) = {
            let model = ui.model.borrow();
            let resolved_owner: Option<String> = match target {
                DraftTarget::Current => model.active_composer_draft_key(),
                DraftTarget::LocalNewThread => None,
                DraftTarget::Thread(owner) => Some(owner.clone()),
            };
            let owner = resolved_owner.as_deref();
            let draft_key = owner.unwrap_or_default().to_owned();
            let payload = model.draft_payload_for(owner);
            let annotation_ids: Vec<String> = model
                .draft_annotations_for(owner)
                .iter()
                .map(|a| a.id.clone())
                .collect();
            let reference_uris: Vec<String> = model
                .draft_references_for(owner)
                .iter()
                .map(|r| r.uri.clone())
                .collect();
            (
                draft_key,
                payload.text,
                model.draft_images_for(owner).to_vec(),
                model.draft_files_for(owner).to_vec(),
                annotation_ids,
                reference_uris,
            )
        };
        let extras = ui.composer_extra_snapshot(&draft_key);
        Self {
            text,
            images,
            files,
            annotation_count: annotation_ids.len(),
            reference_count: reference_uris.len(),
            annotation_ids,
            reference_uris,
            has_confirmed_slash: extras.has_confirmed_slash,
            confirmed_slash_label: extras.confirmed_slash_label,
            has_config_override: extras.has_config_override,
        }
    }

    /// Captures the active main composer's pending content from `UiStore`.
    pub fn capture_from_store(ui: &UiStore) -> Self {
        Self::capture_for_target(ui, &DraftTarget::Current)
    }
}

/// Modal state shown when sending a global draft to a non-empty main composer (`WO-138`, `P1-11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScratchpadSendConflictState {
    pub draft_id: String,
    pub draft_preview: String,
    pub target: DraftTarget,
    pub composer_text_preview: String,
    pub composer_image_count: usize,
    pub composer_file_count: usize,
    pub composer_annotation_count: usize,
    pub composer_reference_count: usize,
    pub composer_has_confirmed_slash: bool,
    pub composer_confirmed_slash_label: Option<String>,
    pub composer_has_savable_content: bool,
}

impl ScratchpadSendConflictState {
    pub fn has_non_persistable_items(&self) -> bool {
        self.composer_has_confirmed_slash
            || self.composer_annotation_count > 0
            || self.composer_reference_count > 0
    }

    /// Returns an explicit user-facing notice whenever the current composer contains confirmed
    /// slash commands, annotations, or references that cannot be persisted into Scratchpad (`P1-11`).
    pub fn non_persistable_warning(&self) -> Option<String> {
        if !self.has_non_persistable_items() {
            return None;
        }
        if self.composer_has_savable_content {
            Some(
                "注意：已确认命令、批注与引用无法转存到草稿纸，替换后将被移除（仅正文与图片/文件会保存为草稿）。"
                    .to_owned(),
            )
        } else {
            Some(
                "注意：当前主输入框仅包含已确认命令、批注或引用，无法转存到草稿纸，替换后将被移除。"
                    .to_owned(),
            )
        }
    }
}

/// User decision in the 3-way scratchpad send conflict dialog (`WO-138`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchpadConflictResolution {
    SaveCurrentAndReplace,
    DirectReplace,
    Cancel,
}

/// Result of evaluating whether sending a draft into the main composer requires confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScratchpadSendDecision {
    ApplyDirectly { draft: GlobalScratchpadDraft },
    NeedsConfirmation(ScratchpadSendConflictState),
}

/// Outcome of resolving a 3-way scratchpad send conflict.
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
    target: DraftTarget,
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
        target,
        composer_text_preview: composer.text_preview(),
        composer_image_count: composer.images.len(),
        composer_file_count: composer.files.len(),
        composer_annotation_count: composer.annotation_count,
        composer_reference_count: composer.reference_count,
        composer_has_confirmed_slash: composer.has_confirmed_slash,
        composer_confirmed_slash_label: composer.confirmed_slash_label.clone(),
        composer_has_savable_content: composer.has_savable_draft_content(),
    })
}

/// Pure state transition applying one of the 3 conflict resolutions to `drafts`.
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
        ScratchpadConflictResolution::Cancel => return None,
    };

    Some(ScratchpadConflictOutcome {
        applied_draft,
        saved_previous_draft,
    })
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

/// Formats a compact human-readable relative timestamp for a scratchpad card.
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

pub(crate) fn truncate_chars_ellipsis(input: &str, max_chars: usize) -> String {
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

/// Complete domain controller for the global Scratchpad panel (`WO-212`).
pub struct ScratchpadManager {
    pub persistence: ScratchpadPersistence,
    pub notes: Vec<ScratchpadNote>,
    pub active_note_id: Option<String>,
    pub search_query: String,
    pub renaming_note_id: Option<String>,
    pub rename_draft_title: String,
    pub editor_composing: bool,
    pub rename_composing: bool,
    pub dirty: bool,
    pub edit_revision: u64,
    pub persisted_revision: u64,
    pub disk_write_count: u64,
    pub debounce_ms: u64,
    pub next_flush_due_ms: Option<i64>,
    pub last_synced_fingerprint: Option<DiskFingerprint>,
    pub last_save_error: Option<String>,
    pub external_conflict: Option<ScratchpadExternalConflict>,
    pub send_conflict: Option<ScratchpadSendConflictState>,
    next_quote_seq: u64,
}

impl ScratchpadManager {
    /// Constructs a manager using `persistence`, loading existing notes or seeding one blank note.
    pub fn new(persistence: ScratchpadPersistence) -> Self {
        let mut mgr = Self {
            persistence,
            notes: Vec::new(),
            active_note_id: None,
            search_query: String::new(),
            renaming_note_id: None,
            rename_draft_title: String::new(),
            editor_composing: false,
            rename_composing: false,
            dirty: false,
            edit_revision: 0,
            persisted_revision: 0,
            disk_write_count: 0,
            debounce_ms: SCRATCHPAD_SAVE_DEBOUNCE_MS,
            next_flush_due_ms: None,
            last_synced_fingerprint: None,
            last_save_error: None,
            external_conflict: None,
            send_conflict: None,
            next_quote_seq: 1,
        };
        mgr.load_initial();
        mgr
    }

    pub fn load_initial(&mut self) {
        match self.persistence.load_initial() {
            Ok(Some(loaded)) => {
                self.notes = loaded.snapshot.notes;
                self.active_note_id = loaded
                    .snapshot
                    .active_note_id
                    .filter(|id| self.notes.iter().any(|n| n.id == *id))
                    .or_else(|| self.notes.first().map(|n| n.id.clone()));
                self.last_synced_fingerprint = Some(loaded.fingerprint);
                self.last_save_error = None;
            }
            Ok(None) => {}
            Err(err) => {
                self.last_save_error = Some(err);
            }
        }
        if self.notes.is_empty() {
            let now_ms = now_epoch_ms();
            let first = ScratchpadNote::new(next_scratchpad_draft_id(), "草稿 1", now_ms);
            self.active_note_id = Some(first.id.clone());
            self.notes.push(first);
        }
    }

    pub fn has_any_conflict_open(&self) -> bool {
        self.external_conflict.is_some() || self.send_conflict.is_some()
    }

    pub fn active_note(&self) -> Option<&ScratchpadNote> {
        let id = self.active_note_id.as_deref()?;
        self.notes.iter().find(|n| n.id == id)
    }

    pub fn active_note_mut(&mut self) -> Option<&mut ScratchpadNote> {
        let id = self.active_note_id.clone()?;
        self.notes.iter_mut().find(|n| n.id == id)
    }

    pub fn disk_snapshot(&self) -> ScratchpadDiskSnapshot {
        ScratchpadDiskSnapshot {
            active_note_id: self.active_note_id.clone(),
            notes: self.notes.clone(),
        }
    }

    fn mark_dirty(&mut self, now_ms: i64) -> u64 {
        self.edit_revision = self.edit_revision.saturating_add(1);
        self.dirty = true;
        self.next_flush_due_ms = Some(now_ms.saturating_add(self.debounce_ms as i64));
        self.edit_revision
    }

    /// Creates a new note at the top, activates it, and marks state dirty for debounced save.
    pub fn create_note(
        &mut self,
        title: Option<String>,
        source_thread_title: Option<String>,
        now_ms: i64,
    ) -> String {
        let next_num = self.notes.len() + 1;
        let resolved_title = title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("草稿 {next_num}"));
        let id = next_scratchpad_draft_id();
        let mut note = ScratchpadNote::new(id.clone(), resolved_title, now_ms);
        note.source_thread_title = source_thread_title;
        self.notes.insert(0, note);
        self.active_note_id = Some(id.clone());
        self.renaming_note_id = None;
        self.rename_draft_title.clear();
        self.mark_dirty(now_ms);
        id
    }

    /// Switches the active editable note to `note_id`.
    pub fn select_note(&mut self, note_id: &str) -> bool {
        if !self.notes.iter().any(|n| n.id == note_id) {
            return false;
        }
        if self.active_note_id.as_deref() == Some(note_id) {
            return false;
        }
        self.active_note_id = Some(note_id.to_owned());
        self.renaming_note_id = None;
        self.rename_draft_title.clear();
        true
    }

    /// Begins inline renaming for `note_id`.
    pub fn begin_rename(&mut self, note_id: &str) -> bool {
        let Some(note) = self.notes.iter().find(|n| n.id == note_id) else {
            return false;
        };
        self.renaming_note_id = Some(note.id.clone());
        self.rename_draft_title = note.title.clone();
        true
    }

    /// Renames `note_id` to `new_title`, updating timestamp and arming debounced persistence.
    pub fn rename_note(&mut self, note_id: &str, new_title: &str, now_ms: i64) -> bool {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(note) = self.notes.iter_mut().find(|n| n.id == note_id) else {
            return false;
        };
        if note.title == trimmed {
            if self.renaming_note_id.as_deref() == Some(note_id) {
                self.renaming_note_id = None;
                self.rename_draft_title.clear();
            }
            return false;
        }
        note.title = trimmed.to_owned();
        note.updated_at_ms = now_ms;
        if self.renaming_note_id.as_deref() == Some(note_id) {
            self.renaming_note_id = None;
            self.rename_draft_title.clear();
        }
        self.mark_dirty(now_ms);
        true
    }

    pub fn commit_rename(&mut self, now_ms: i64) -> bool {
        let Some(id) = self.renaming_note_id.clone() else {
            return false;
        };
        let title = self.rename_draft_title.clone();
        let renamed = self.rename_note(&id, &title, now_ms);
        self.renaming_note_id = None;
        self.rename_draft_title.clear();
        renamed
    }

    /// Real-time text edit on the currently active note (arms debounced disk persistence).
    pub fn edit_active_content(&mut self, new_content: String, now_ms: i64) -> Option<u64> {
        let active_id = match self.active_note_id.clone() {
            Some(id) => id,
            None => self.create_note(None, None, now_ms),
        };
        let note = self.notes.iter_mut().find(|n| n.id == active_id)?;
        if note.content == new_content {
            return None;
        }
        note.content = new_content;
        note.updated_at_ms = now_ms;
        Some(self.mark_dirty(now_ms))
    }

    /// Clears text and all attachments on the active note and arms debounced disk persistence.
    pub fn clear_active_note(&mut self, now_ms: i64) -> Option<u64> {
        let note = self.active_note_mut()?;
        if note.content.is_empty() && note.images.is_empty() && note.files.is_empty() {
            return None;
        }
        note.content.clear();
        note.images.clear();
        note.files.clear();
        note.updated_at_ms = now_ms;
        Some(self.mark_dirty(now_ms))
    }

    /// Deletes a note by ID (maintaining at least one active editable note if list becomes empty).
    pub fn delete_note(&mut self, note_id: &str, now_ms: i64) -> bool {
        let Some(pos) = self.notes.iter().position(|n| n.id == note_id) else {
            return false;
        };
        self.notes.remove(pos);
        self.persistence.mirror_sqlite_delete(note_id);
        if self.renaming_note_id.as_deref() == Some(note_id) {
            self.renaming_note_id = None;
            self.rename_draft_title.clear();
        }
        if self
            .send_conflict
            .as_ref()
            .is_some_and(|c| c.draft_id == note_id)
        {
            self.send_conflict = None;
        }
        if self.active_note_id.as_deref() == Some(note_id) {
            self.active_note_id = self.notes.first().map(|n| n.id.clone());
        }
        if self.notes.is_empty() {
            let fresh = ScratchpadNote::new(next_scratchpad_draft_id(), "草稿 1", now_ms);
            self.active_note_id = Some(fresh.id.clone());
            self.notes.push(fresh);
        }
        self.mark_dirty(now_ms);
        true
    }

    /// Saves a non-empty main composer snapshot as a new note at the top.
    pub fn save_composer_snapshot(
        &mut self,
        snapshot: &ComposerContentSnapshot,
        source_thread_title: Option<String>,
        now_ms: i64,
    ) -> Option<ScratchpadNote> {
        if !snapshot.has_savable_draft_content() {
            return None;
        }
        let id = next_scratchpad_draft_id();
        let title = derive_note_title(&snapshot.text, source_thread_title.as_deref());
        let note = ScratchpadNote {
            id: id.clone(),
            title,
            content: snapshot.text.clone(),
            images: snapshot.images.clone(),
            files: snapshot.files.clone(),
            source_thread_title,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.notes.insert(0, note.clone());
        self.active_note_id = Some(id);
        self.persistence.mirror_sqlite_upsert(&note);
        self.mark_dirty(now_ms);
        Some(note)
    }

    /// Attaches an image to the active note (bounded by `MAX_IMAGES_PER_MESSAGE`).
    pub fn attach_image_to_active(
        &mut self,
        image: ImageAttachment,
        now_ms: i64,
    ) -> Result<u64, String> {
        let Some(note) = self.active_note_mut() else {
            return Err("当前无可用草稿".to_owned());
        };
        if note.images.len() >= MAX_IMAGES_PER_MESSAGE {
            return Err(format!("单条草稿最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"));
        }
        note.images.push(image);
        note.updated_at_ms = now_ms;
        Ok(self.mark_dirty(now_ms))
    }

    /// Removes an image attachment from the active note.
    pub fn remove_image_from_active(&mut self, image_id: &str, now_ms: i64) -> Option<u64> {
        let note = self.active_note_mut()?;
        let before = note.images.len();
        note.images.retain(|i| i.id != image_id);
        if note.images.len() == before {
            return None;
        }
        note.updated_at_ms = now_ms;
        Some(self.mark_dirty(now_ms))
    }

    /// Attaches a deduplicated file path to the active note.
    pub fn attach_file_to_active(&mut self, file: FilePathAttachment, now_ms: i64) -> Option<u64> {
        let note = self.active_note_mut()?;
        if note.files.iter().any(|f| f.matches_same_path(&file)) {
            return None;
        }
        note.files.push(file);
        note.updated_at_ms = now_ms;
        Some(self.mark_dirty(now_ms))
    }

    /// Removes a file attachment from the active note.
    pub fn remove_file_from_active(&mut self, path: &str, now_ms: i64) -> Option<u64> {
        let note = self.active_note_mut()?;
        let before = note.files.len();
        note.files
            .retain(|f| !FilePathAttachment::matches_path_str(&f.path, path));
        if note.files.len() == before {
            return None;
        }
        note.updated_at_ms = now_ms;
        Some(self.mark_dirty(now_ms))
    }

    /// Ingests local filesystem paths (images or files) into the active note.
    pub fn ingest_paths(&mut self, paths: &[PathBuf], now_ms: i64) -> (usize, Option<String>) {
        let mut added = 0usize;
        let mut err_msg = None;
        let att_dir = self.persistence.attachments_dir.clone();
        for path in paths {
            if path.is_file() && is_supported_image_file_extension(path) {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string);
                if let Ok(bytes) = std::fs::read(path)
                    && let Ok(att) =
                        ingest_image_bytes(&att_dir, &bytes, None, name.as_deref(), now_ms)
                {
                    match self.attach_image_to_active(att, now_ms) {
                        Ok(_) => added += 1,
                        Err(e) => err_msg = Some(e),
                    }
                }
            } else if let Some(file_att) = FilePathAttachment::from_path(path)
                && self.attach_file_to_active(file_att, now_ms).is_some()
            {
                added += 1;
            }
        }
        (added, err_msg)
    }

    /// Handles `Input::on_paste` pasted images and `file://` URIs.
    pub fn ingest_paste_event(
        &mut self,
        paste: &PasteEvent,
        now_ms: i64,
    ) -> (usize, Option<String>) {
        let mut added = 0usize;
        let mut err_msg = None;
        let att_dir = self.persistence.attachments_dir.clone();
        for file in &paste.files {
            if file.data.is_empty() {
                continue;
            }
            let mime_hint = (!file.mime.trim().is_empty()).then_some(file.mime.as_str());
            let name_hint = (!file.name.trim().is_empty()).then_some(file.name.as_str());
            if let Ok(att) = ingest_image_bytes(&att_dir, &file.data, mime_hint, name_hint, now_ms)
            {
                match self.attach_image_to_active(att, now_ms) {
                    Ok(_) => added += 1,
                    Err(e) => {
                        err_msg = Some(e);
                        break;
                    }
                }
            }
        }
        let mut local_paths = Vec::new();
        for uri in &paste.uris {
            if let Some(p) = decode_file_uri_to_path(uri) {
                local_paths.push(p);
            }
        }
        if !local_paths.is_empty() {
            let (p_added, p_err) = self.ingest_paths(&local_paths, now_ms);
            added += p_added;
            if p_err.is_some() {
                err_msg = p_err;
            }
        }
        (added, err_msg)
    }

    /// Checks whether the disk file changed externally.
    ///
    /// - If `!self.dirty` and disk changed externally: silently reloads the newer disk version and
    ///   returns `Ok(true)`.
    /// - If `self.dirty` and disk changed externally: raises `self.external_conflict` without
    ///   overwriting either side and returns `Ok(true)`.
    pub fn check_external_disk_change(&mut self, now_ms: i64) -> Result<bool, String> {
        let Some(disk) = self.persistence.read_disk()? else {
            return Ok(false);
        };
        let unchanged = self
            .last_synced_fingerprint
            .as_ref()
            .is_some_and(|fp| fp.matches_content(&disk.fingerprint));
        if unchanged {
            return Ok(false);
        }
        if self.dirty {
            let summary = format!(
                "检测到外部修改了草稿纸文件（磁盘共 {} 条草稿，本地有未落盘编辑）",
                disk.snapshot.notes.len()
            );
            self.external_conflict = Some(ScratchpadExternalConflict {
                disk_snapshot: disk.snapshot,
                disk_fingerprint: disk.fingerprint,
                detected_at_ms: now_ms,
                summary,
            });
            return Ok(true);
        }
        self.notes = disk.snapshot.notes;
        self.active_note_id = disk
            .snapshot
            .active_note_id
            .filter(|id| self.notes.iter().any(|n| n.id == *id))
            .or_else(|| self.notes.first().map(|n| n.id.clone()));
        if self.notes.is_empty() {
            let fresh = ScratchpadNote::new(next_scratchpad_draft_id(), "草稿 1", now_ms);
            self.active_note_id = Some(fresh.id.clone());
            self.notes.push(fresh);
        }
        self.last_synced_fingerprint = Some(disk.fingerprint);
        self.external_conflict = None;
        Ok(true)
    }

    /// Flushes dirty edits to disk only when `now_ms >= next_flush_due_ms` (debounce window).
    pub fn flush_if_due(&mut self, now_ms: i64) -> ScratchpadFlushOutcome {
        if !self.dirty {
            return ScratchpadFlushOutcome::NotDue;
        }
        if let Some(due) = self.next_flush_due_ms
            && now_ms < due
        {
            return ScratchpadFlushOutcome::NotDue;
        }
        self.flush_now(now_ms)
    }

    /// Immediately attempts to flush dirty edits to disk, performing external modification conflict
    /// detection BEFORE writing so external disk edits (including files created externally before
    /// first sync, `P2-1`) are never silently overwritten.
    pub fn flush_now(&mut self, now_ms: i64) -> ScratchpadFlushOutcome {
        if !self.dirty {
            return ScratchpadFlushOutcome::NotDue;
        }
        if self.external_conflict.is_some() {
            return ScratchpadFlushOutcome::ExternalConflictDetected;
        }

        // Conflict check against on-disk fingerprint before writing.
        match self.persistence.read_disk() {
            Ok(Some(disk)) => {
                let matches_synced = self
                    .last_synced_fingerprint
                    .as_ref()
                    .is_some_and(|synced| synced.matches_content(&disk.fingerprint));
                if !matches_synced {
                    let summary = format!(
                        "草稿纸文件已被外部修改（磁盘 {} 条，当前本地有未落盘修改）",
                        disk.snapshot.notes.len()
                    );
                    self.external_conflict = Some(ScratchpadExternalConflict {
                        disk_snapshot: disk.snapshot,
                        disk_fingerprint: disk.fingerprint,
                        detected_at_ms: now_ms,
                        summary,
                    });
                    return ScratchpadFlushOutcome::ExternalConflictDetected;
                }
            }
            Ok(None) => {}
            Err(err) => {
                self.last_save_error = Some(err.clone());
                return ScratchpadFlushOutcome::Error(err);
            }
        }

        self.write_local_snapshot_to_disk()
    }

    fn write_local_snapshot_to_disk(&mut self) -> ScratchpadFlushOutcome {
        let snapshot = self.disk_snapshot();
        match self.persistence.write_disk_atomic(&snapshot) {
            Ok(fp) => {
                if let Some(active) = self.active_note() {
                    self.persistence.mirror_sqlite_upsert(active);
                }
                self.last_synced_fingerprint = Some(fp);
                self.dirty = false;
                self.next_flush_due_ms = None;
                self.persisted_revision = self.edit_revision;
                self.disk_write_count = self.disk_write_count.saturating_add(1);
                self.last_save_error = None;
                ScratchpadFlushOutcome::Saved {
                    revision: self.persisted_revision,
                    write_count: self.disk_write_count,
                }
            }
            Err(err) => {
                self.last_save_error = Some(err.clone());
                ScratchpadFlushOutcome::Error(err)
            }
        }
    }

    /// Resolves an active [`ScratchpadExternalConflict`] via one of the two explicit choices:
    /// - [`ScratchpadExternalConflictAction::KeepLocal`]: force-writes local notes to disk;
    /// - [`ScratchpadExternalConflictAction::ReloadFromDisk`]: discards local edits and reloads disk.
    pub fn resolve_external_conflict(
        &mut self,
        action: ScratchpadExternalConflictAction,
    ) -> Result<ScratchpadFlushOutcome, String> {
        let Some(conflict) = self.external_conflict.take() else {
            return Ok(ScratchpadFlushOutcome::NotDue);
        };
        match action {
            ScratchpadExternalConflictAction::KeepLocal => {
                let outcome = self.write_local_snapshot_to_disk();
                if let ScratchpadFlushOutcome::Error(ref e) = outcome {
                    return Err(e.clone());
                }
                Ok(outcome)
            }
            ScratchpadExternalConflictAction::ReloadFromDisk => {
                self.notes = conflict.disk_snapshot.notes;
                self.active_note_id = conflict
                    .disk_snapshot
                    .active_note_id
                    .filter(|id| self.notes.iter().any(|n| n.id == *id))
                    .or_else(|| self.notes.first().map(|n| n.id.clone()));
                if self.notes.is_empty() {
                    let fresh =
                        ScratchpadNote::new(next_scratchpad_draft_id(), "草稿 1", now_epoch_ms());
                    self.active_note_id = Some(fresh.id.clone());
                    self.notes.push(fresh);
                }
                self.last_synced_fingerprint = Some(conflict.disk_fingerprint);
                self.dirty = false;
                self.next_flush_due_ms = None;
                self.persisted_revision = self.edit_revision;
                self.last_save_error = None;
                Ok(ScratchpadFlushOutcome::NotDue)
            }
        }
    }

    /// Evaluates sending `note_id` to `target` (the currently active session's explicit
    /// [`DraftTarget`]). Empty notes are ignored (`P2-8`). If the main composer is empty, removes
    /// the note (keeping at least one empty note if needed) and returns the ordered `Vec<UiIntent>`
    /// of `MutateDraft` mutations (clearing prior annotations/references per `P1-1`).
    /// If non-empty, populates `self.send_conflict` and returns `None`.
    pub fn request_send_note_to_composer(
        &mut self,
        note_id: &str,
        composer: &ComposerContentSnapshot,
        target: DraftTarget,
        now_ms: i64,
    ) -> Option<Vec<UiIntent>> {
        let note = self.notes.iter().find(|n| n.id == note_id)?.clone();
        if note.is_empty() {
            return None;
        }
        let draft = note.to_global_draft();
        match evaluate_send_draft_to_composer(&draft, composer, target.clone()) {
            ScratchpadSendDecision::ApplyDirectly { draft } => {
                self.remove_note_after_send(&draft.id, now_ms);
                Some(build_replace_composer_intents(
                    &target, composer, &draft, true,
                ))
            }
            ScratchpadSendDecision::NeedsConfirmation(conflict) => {
                self.send_conflict = Some(conflict);
                None
            }
        }
    }

    /// Resolves a pending 3-way main-composer send conflict, returning the `MutateDraft` intents
    /// targeting the captured explicit [`DraftTarget`] (clearing prior annotations/references per
    /// `P1-1`, or `None` on `Cancel`).
    pub fn resolve_send_conflict(
        &mut self,
        resolution: ScratchpadConflictResolution,
        composer: &ComposerContentSnapshot,
        source_thread_title: Option<String>,
        now_ms: i64,
    ) -> Option<(Vec<UiIntent>, bool)> {
        let conflict = self.send_conflict.take()?;
        if resolution == ScratchpadConflictResolution::Cancel {
            return None;
        }
        let mut global_drafts: Vec<GlobalScratchpadDraft> = self
            .notes
            .iter()
            .map(ScratchpadNote::to_global_draft)
            .collect();
        let outcome = apply_scratchpad_conflict_resolution(
            &mut global_drafts,
            &conflict.draft_id,
            composer,
            resolution,
            next_scratchpad_draft_id(),
            source_thread_title,
            now_ms,
        )?;
        let saved_prev = outcome.saved_previous_draft.is_some();
        if let Some(ref prev) = outcome.saved_previous_draft {
            let prev_note = ScratchpadNote::from_global_draft(prev.clone());
            self.persistence.mirror_sqlite_upsert(&prev_note);
            self.notes.insert(0, prev_note);
        }
        self.remove_note_after_send(&outcome.applied_draft.id, now_ms);
        let intents = build_replace_composer_intents(
            &conflict.target,
            composer,
            &outcome.applied_draft,
            true,
        );
        Some((intents, saved_prev))
    }

    /// Builds an explicit-target `UiIntent::MutateDraft` citing `note_id` as a quote annotation
    /// into `target` without clearing or replacing existing composer text.
    pub fn build_quote_note_intent(
        &mut self,
        note_id: &str,
        target: DraftTarget,
    ) -> Option<UiIntent> {
        let note = self.notes.iter().find(|n| n.id == note_id)?;
        let quote = note.content.trim();
        if quote.is_empty() {
            return None;
        }
        let seq = self.next_quote_seq;
        self.next_quote_seq = self.next_quote_seq.saturating_add(1);
        let ann = DraftAnnotation::new(
            format!("scratch-quote-{seq}"),
            SCRATCHPAD_QUOTE_TARGET_ID.to_owned(),
            0..quote.len(),
            quote.to_owned(),
            "",
        );
        Some(UiIntent::MutateDraft {
            target_owner: target.into_target_owner(),
            expected_version: None,
            mutation: DraftMutation::UpsertAnnotation(ann),
        })
    }

    fn remove_note_after_send(&mut self, note_id: &str, now_ms: i64) {
        self.notes.retain(|n| n.id != note_id);
        self.persistence.mirror_sqlite_delete(note_id);
        if self.active_note_id.as_deref() == Some(note_id) {
            self.active_note_id = self.notes.first().map(|n| n.id.clone());
        }
        if self.notes.is_empty() {
            let fresh = ScratchpadNote::new(next_scratchpad_draft_id(), "草稿 1", now_ms);
            self.active_note_id = Some(fresh.id.clone());
            self.notes.push(fresh);
        }
        self.mark_dirty(now_ms);
    }
}

/// Builds the ordered sequence of explicit-target [`UiIntent::MutateDraft`] intents replacing
/// `target`'s composer content with `draft` (never auto-submitting).
///
/// When `clear_annotations_and_refs` is `true` (Scratchpad send / 3-way conflict replacement,
/// matching GPUI baseline `WO-138`), prior `DraftAnnotation`s and `ThreadReference`s are removed
/// before writing the replacement text/attachments (`P1-1`). When `false` (clearing after
/// `save_composer_to_scratchpad`), existing annotations and references are preserved.
pub fn build_replace_composer_intents(
    target: &DraftTarget,
    previous_composer: &ComposerContentSnapshot,
    draft: &GlobalScratchpadDraft,
    clear_annotations_and_refs: bool,
) -> Vec<UiIntent> {
    let owner = target.clone().into_target_owner();
    let mut intents = Vec::new();
    for old_img in &previous_composer.images {
        intents.push(UiIntent::MutateDraft {
            target_owner: owner.clone(),
            expected_version: None,
            mutation: DraftMutation::RemoveImage(old_img.id.clone()),
        });
    }
    for old_file in &previous_composer.files {
        intents.push(UiIntent::MutateDraft {
            target_owner: owner.clone(),
            expected_version: None,
            mutation: DraftMutation::RemoveFile(old_file.path.clone()),
        });
    }
    if clear_annotations_and_refs {
        for ann_id in &previous_composer.annotation_ids {
            intents.push(UiIntent::MutateDraft {
                target_owner: owner.clone(),
                expected_version: None,
                mutation: DraftMutation::RemoveAnnotation(ann_id.clone()),
            });
        }
        for ref_uri in &previous_composer.reference_uris {
            intents.push(UiIntent::MutateDraft {
                target_owner: owner.clone(),
                expected_version: None,
                mutation: DraftMutation::RemoveReference(ref_uri.clone()),
            });
        }
    }
    for img in &draft.images {
        intents.push(UiIntent::MutateDraft {
            target_owner: owner.clone(),
            expected_version: None,
            mutation: DraftMutation::AttachImage(img.clone()),
        });
    }
    for file in &draft.files {
        intents.push(UiIntent::MutateDraft {
            target_owner: owner.clone(),
            expected_version: None,
            mutation: DraftMutation::AttachFile(file.clone()),
        });
    }
    intents.push(UiIntent::MutateDraft {
        target_owner: owner,
        expected_version: None,
        mutation: DraftMutation::SetText(draft.content.clone()),
    });
    intents
}

fn decode_file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = if let Some(rest) = trimmed.strip_prefix("file:///") {
        if cfg!(windows) {
            rest.replace('/', "\\")
        } else {
            format!("/{rest}")
        }
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest.to_owned()
    } else {
        trimmed.to_owned()
    };
    let decoded = raw.replace("%20", " ");
    (!decoded.trim().is_empty()).then(|| PathBuf::from(decoded))
}

pub(crate) fn sync_conflict_overlay_flag(ui: &UiStore, open: bool) {
    let changed = {
        let mut overlays = ui.overlays.borrow_mut();
        if overlays.scratchpad_conflict_open != open {
            overlays.scratchpad_conflict_open = open;
            true
        } else {
            false
        }
    };
    if changed {
        let next = ui.signals.overlay_rev.get_untracked().saturating_add(1);
        ui.signals.overlay_rev.set(next);
    }
}

/// Resolves the stable long-lived Owner anchoring debounced Scratchpad save timers (`P1-08`).
///
/// Strictly prefers `ctrl.save_owner` when live, falling back to `ui.app_owner`, and NEVER binds
/// to an inner `dynamic` input callback's ephemeral Owner.
pub fn resolve_scratchpad_save_owner(ui: &UiStore, ctrl: &super::AuxController) -> Owner {
    ctrl.save_owner
        .filter(Owner::is_live)
        .unwrap_or(ui.app_owner)
}

/// Executes a debounced Scratchpad flush callback if `expected_rev` is still the latest dirty
/// edit revision (`P1-08`). Older superseded timers become strict no-ops.
pub fn run_debounced_scratchpad_flush_callback(
    ui: &UiStore,
    ctrl: &Rc<std::cell::RefCell<super::AuxController>>,
    expected_rev: u64,
) -> Option<ScratchpadFlushOutcome> {
    let (outcome, conflict_open) = {
        let mut guard = ctrl.borrow_mut();
        if guard.scratchpad.edit_revision != expected_rev || !guard.scratchpad.dirty {
            return None;
        }
        let out = guard.scratchpad.flush_now(now_epoch_ms());
        let open = guard.scratchpad.has_any_conflict_open();
        guard.bump_scratchpad();
        (out, open)
    };
    sync_conflict_overlay_flag(ui, conflict_open);
    if matches!(outcome, ScratchpadFlushOutcome::ExternalConflictDetected) {
        let _ = show_aux_toast(
            ui,
            ToastTone::Warning,
            "草稿纸文件在外部被修改，请选择保留本地或重新加载磁盘",
        );
    } else if let ScratchpadFlushOutcome::Error(ref err) = outcome {
        let _ = show_aux_toast(ui, ToastTone::Error, err.clone());
    }
    Some(outcome)
}

/// Schedules a debounced flush on the NSH timer loop under the controller's stable long-lived
/// `save_owner` (`ui.app_owner`) so inner `dynamic` redraws NEVER cancel pending saves (`P1-08`).
pub(crate) fn schedule_debounced_scratchpad_flush(
    ui: Rc<UiStore>,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    expected_rev: u64,
) {
    let (delay_ms, stable_owner) = {
        let mut guard = ctrl.borrow_mut();
        let owner = resolve_scratchpad_save_owner(&ui, &guard);
        guard.save_owner = Some(owner);
        (guard.scratchpad.debounce_ms, owner)
    };
    if try_os().is_none() {
        return;
    }
    if let Some(prev) = ctrl.borrow_mut().pending_scratchpad_flush.take() {
        prev.cancel();
    }
    let ui_weak = Rc::downgrade(&ui);
    let ctrl_weak = Rc::downgrade(&ctrl);
    let spawned = stable_owner.run(move || {
        set_timeout(Duration::from_millis(delay_ms), move || {
            let Some(ui_rc) = ui_weak.upgrade() else {
                return;
            };
            let Some(ctrl_rc) = ctrl_weak.upgrade() else {
                return;
            };
            ctrl_rc.borrow_mut().pending_scratchpad_flush = None;
            let _ = run_debounced_scratchpad_flush_callback(&ui_rc, &ctrl_rc, expected_rev);
        })
    });
    ctrl.borrow_mut().pending_scratchpad_flush = Some(spawned);
}

fn ui_font_size(theme: &NshTheme) -> Points {
    px(theme.typo.ui_size.max(SCRATCHPAD_MIN_UI_FONT_PX))
}

/// Renders the global Scratchpad tab (`WO-212`) with zero `< 15px` UI text, no model/thinking
/// controls, and strict signal isolation (`scratchpad_rev`, `theme_mode`, `overlay_rev` only —
/// NEVER subscribing to `btw_stream_rev`, `btw_structure_rev`, or `aux_rev`, `P1-15`).
pub fn render_scratchpad_view(
    cx: &FeatureCtx,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
) -> AnyElement {
    let cx_dyn = cx.clone();
    dynamic(move || {
        let scratchpad_rev = ctrl.borrow().scratchpad_rev;
        let _ = scratchpad_rev.get();
        let _ = cx_dyn.store.signals.theme_mode.get();
        let _ = cx_dyn.store.signals.overlay_rev.get();

        let theme = current_theme();
        let font_px = ui_font_size(&theme);
        let hover_bg = theme.hover;
        let active_bg = theme.active;

        let (
            notes,
            active_note_id,
            active_note,
            search_query,
            renaming_note_id,
            rename_draft_title,
            dirty,
            last_save_error,
            external_conflict,
            send_conflict,
        ) = {
            let guard = ctrl.borrow();
            let sp = &guard.scratchpad;
            (
                sp.notes.clone(),
                sp.active_note_id.clone(),
                sp.active_note().cloned(),
                sp.search_query.clone(),
                sp.renaming_note_id.clone(),
                sp.rename_draft_title.clone(),
                sp.dirty,
                sp.last_save_error.clone(),
                sp.external_conflict.clone(),
                sp.send_conflict.clone(),
            )
        };

        let now_ms = now_epoch_ms();
        let total_count = notes.len();
        let filtered: Vec<&ScratchpadNote> = notes
            .iter()
            .filter(|n| n.matches_query(&search_query))
            .collect();

        let status_label = if external_conflict.is_some() {
            "外部冲突待处理"
        } else if last_save_error.is_some() {
            "保存失败"
        } else if dirty {
            "自动保存中…"
        } else {
            "已落盘保存"
        };

        let ctrl_new = Rc::clone(&ctrl);
        let ui_new = Rc::clone(&cx_dyn.store);

        let ctrl_save_now = Rc::clone(&ctrl);
        let ui_save_now = Rc::clone(&cx_dyn.store);

        // Scope header bar (strictly no model / thinking / mode bindings)
        let scope_bar = view()
            .test_id("scratchpad-scope-bar")
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                text("全局共享 · 所有会话可见")
                    .text_size(font_px)
                    .text_color(theme.text_muted)
                    .truncate(),
            )
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .child(
                        text(status_label)
                            .text_size(font_px)
                            .text_color(if external_conflict.is_some() {
                                theme.caution
                            } else if last_save_error.is_some() {
                                theme.bad
                            } else {
                                theme.text_faint
                            }),
                    )
                    .child(
                        view()
                            .test_id("btn-scratchpad-new-note")
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.brand)
                            .cursor_pointer()
                            .hover({
                                let bg = theme.brand_hover;
                                move |s| s.bg(bg)
                            })
                            .flex()
                            .items_center()
                            .on_press(move || {
                                let source_title = ui_new
                                    .model
                                    .borrow()
                                    .active_display_thread()
                                    .map(|t| t.title.clone())
                                    .filter(|t| !t.trim().is_empty());
                                let rev = {
                                    let mut guard = ctrl_new.borrow_mut();
                                    let _ = guard.scratchpad.create_note(
                                        None,
                                        source_title,
                                        now_epoch_ms(),
                                    );
                                    let r = guard.scratchpad.edit_revision;
                                    guard.bump_scratchpad();
                                    r
                                };
                                schedule_debounced_scratchpad_flush(
                                    Rc::clone(&ui_new),
                                    Rc::clone(&ctrl_new),
                                    rev,
                                );
                            })
                            .child(
                                text("+ 新建")
                                    .text_size(font_px)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.brand_fg),
                            ),
                    ),
            );

        // External disk conflict resolution banner (Keep Local / Reload from Disk)
        let external_conflict_banner: Option<AnyElement> = external_conflict.map(|conflict| {
            let ctrl_keep = Rc::clone(&ctrl);
            let ui_keep = Rc::clone(&cx_dyn.store);
            let ctrl_reload = Rc::clone(&ctrl);
            let ui_reload = Rc::clone(&cx_dyn.store);

            view()
                .test_id("scratchpad-external-conflict-banner")
                .p(px(12.))
                .rounded(px(10.))
                .bg(theme.caution.opacity(0.14))
                .border_1()
                .border_color(theme.caution.opacity(0.45))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text("磁盘文件已被外部修改")
                        .text_size(font_px)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(conflict.summary))
                        .text_size(font_px)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .test_id("btn-scratchpad-conflict-keep-local")
                                .flex_1()
                                .h(px(34.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.brand)
                                .cursor_pointer()
                                .hover({
                                    let bg = theme.brand_hover;
                                    move |s| s.bg(bg)
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let res = {
                                        let mut guard = ctrl_keep.borrow_mut();
                                        let r = guard.scratchpad.resolve_external_conflict(
                                            ScratchpadExternalConflictAction::KeepLocal,
                                        );
                                        guard.bump_scratchpad();
                                        r
                                    };
                                    let open = ctrl_keep.borrow().scratchpad.has_any_conflict_open();
                                    sync_conflict_overlay_flag(&ui_keep, open);
                                    match res {
                                        Ok(_) => show_aux_toast(
                                            &ui_keep,
                                            ToastTone::Success,
                                            "已保留本地版本并覆盖磁盘草稿",
                                        ),
                                        Err(e) => show_aux_toast(&ui_keep, ToastTone::Error, e),
                                    }
                                })
                                .child(
                                    text("保留本地")
                                        .text_size(font_px)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.brand_fg),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-scratchpad-conflict-reload-disk")
                                .flex_1()
                                .h(px(34.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let _ = {
                                        let mut guard = ctrl_reload.borrow_mut();
                                        let r = guard.scratchpad.resolve_external_conflict(
                                            ScratchpadExternalConflictAction::ReloadFromDisk,
                                        );
                                        guard.bump_scratchpad();
                                        r
                                    };
                                    let open =
                                        ctrl_reload.borrow().scratchpad.has_any_conflict_open();
                                    sync_conflict_overlay_flag(&ui_reload, open);
                                    show_aux_toast(
                                        &ui_reload,
                                        ToastTone::Info,
                                        "已重新加载磁盘草稿内容",
                                    );
                                })
                                .child(
                                    text("重新加载磁盘")
                                        .text_size(font_px)
                                        .text_color(theme.text),
                                ),
                        ),
                )
                .into_element()
        });

        // Active note editor card
        let active_content = active_note
            .as_ref()
            .map(|n| n.content.clone())
            .unwrap_or_default();
        let active_title = active_note
            .as_ref()
            .map(ScratchpadNote::display_title)
            .unwrap_or_else(|| "未命名草稿".to_owned());
        let active_images = active_note
            .as_ref()
            .map(|n| n.images.clone())
            .unwrap_or_default();
        let active_files = active_note
            .as_ref()
            .map(|n| n.files.clone())
            .unwrap_or_default();
        let active_id_for_actions = active_note.as_ref().map(|n| n.id.clone());
        let editor_has_content = active_note.as_ref().is_some_and(|n| !n.is_empty());
        let is_renaming_active = active_id_for_actions
            .as_deref()
            .is_some_and(|id| renaming_note_id.as_deref() == Some(id));

        let ctrl_ed_chg = Rc::clone(&ctrl);
        let ui_ed_chg = Rc::clone(&cx_dyn.store);
        let ctrl_ed_comp = Rc::clone(&ctrl);
        let ctrl_ed_paste = Rc::clone(&ctrl);
        let ui_ed_paste = Rc::clone(&cx_dyn.store);

        let ctrl_attach = Rc::clone(&ctrl);
        let ui_attach = Rc::clone(&cx_dyn.store);

        let ctrl_clear = Rc::clone(&ctrl);
        let ui_clear = Rc::clone(&cx_dyn.store);

        let ctrl_quote_active = Rc::clone(&ctrl);
        let cx_quote_active = cx_dyn.clone();

        let ctrl_send_active = Rc::clone(&ctrl);
        let cx_send_active = cx_dyn.clone();

        let editor_header = if is_renaming_active {
            let ctrl_rn_chg = Rc::clone(&ctrl);
            let ctrl_rn_comp = Rc::clone(&ctrl);
            let ctrl_rn_sub = Rc::clone(&ctrl);
            let ui_rn_sub = Rc::clone(&cx_dyn.store);
            let ctrl_rn_ok = Rc::clone(&ctrl);
            let ui_rn_ok = Rc::clone(&cx_dyn.store);

            view()
                .px(px(10.))
                .py(px(7.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    input()
                        .test_id("input-scratchpad-rename")
                        .flex_1()
                        .min_w(px(0.))
                        .value(rename_draft_title)
                        .placeholder("输入草稿标题…")
                        .placeholder_color(theme.text_faint)
                        .text_size(font_px)
                        .text_color(theme.text)
                        .on_composition_change(move |comp: &Composition| {
                            ctrl_rn_comp.borrow_mut().scratchpad.rename_composing = comp.composing;
                        })
                        .on_change(move |val: &str| {
                            let mut guard = ctrl_rn_chg.borrow_mut();
                            guard.scratchpad.rename_draft_title = val.to_owned();
                            guard.bump_scratchpad();
                        })
                        .on_submit(move |_: &str| {
                            let rev = {
                                let mut guard = ctrl_rn_sub.borrow_mut();
                                if guard.scratchpad.rename_composing {
                                    None
                                } else {
                                    let ok = guard.scratchpad.commit_rename(now_epoch_ms());
                                    guard.bump_scratchpad();
                                    ok.then_some(guard.scratchpad.edit_revision)
                                }
                            };
                            if let Some(rev) = rev {
                                schedule_debounced_scratchpad_flush(
                                    Rc::clone(&ui_rn_sub),
                                    Rc::clone(&ctrl_rn_sub),
                                    rev,
                                );
                            }
                        }),
                )
                .child(
                    view()
                        .test_id("btn-scratchpad-rename-confirm")
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.brand)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let rev = {
                                let mut guard = ctrl_rn_ok.borrow_mut();
                                let ok = guard.scratchpad.commit_rename(now_epoch_ms());
                                guard.bump_scratchpad();
                                ok.then_some(guard.scratchpad.edit_revision)
                            };
                            if let Some(rev) = rev {
                                schedule_debounced_scratchpad_flush(
                                    Rc::clone(&ui_rn_ok),
                                    Rc::clone(&ctrl_rn_ok),
                                    rev,
                                );
                            }
                        })
                        .child(
                            text("完成")
                                .text_size(font_px)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.brand_fg),
                        ),
                )
        } else {
            let ctrl_rn_start = Rc::clone(&ctrl);
            let rn_id = active_id_for_actions.clone();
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
                    text(SharedString::from(active_title))
                        .text_size(font_px)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .truncate(),
                )
                .child(
                    view()
                        .test_id("btn-scratchpad-rename-active")
                        .h(px(28.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .on_press(move || {
                            if let Some(ref id) = rn_id {
                                let mut guard = ctrl_rn_start.borrow_mut();
                                if guard.scratchpad.begin_rename(id) {
                                    guard.bump_scratchpad();
                                }
                            }
                        })
                        .child(
                            text("重命名")
                                .text_size(font_px)
                                .text_color(theme.text_muted),
                        ),
                )
        };

        let mut editor_card = view()
            .test_id("scratchpad-editor-card")
            .flex_shrink_0()
            .rounded(px(12.))
            .bg(theme.floating)
            .border_1()
            .border_color(theme.line_strong)
            .shadow(theme.sh_floating.clone())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(editor_header);

        if !active_images.is_empty() || !active_files.is_empty() {
            let mut att_row = view()
                .test_id("scratchpad-editor-attachments")
                .px(px(10.))
                .pt(px(8.))
                .pb(px(4.))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.));
            for (ix, att) in active_images.iter().enumerate() {
                let rm_id = att.id.clone();
                let ctrl_rm = Rc::clone(&ctrl);
                let ui_rm = Rc::clone(&cx_dyn.store);
                att_row = att_row.child(
                    view()
                        .test_id(&format!("scratchpad-ed-img-{ix}"))
                        .h(px(30.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(att.display_name()))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(
                            view()
                                .test_id(&format!("scratchpad-ed-img-rm-{ix}"))
                                .w(px(24.))
                                .h(px(24.))
                                .rounded(theme.r_chip)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let rev = {
                                        let mut guard = ctrl_rm.borrow_mut();
                                        let r = guard
                                            .scratchpad
                                            .remove_image_from_active(&rm_id, now_epoch_ms());
                                        if r.is_some() {
                                            guard.bump_scratchpad();
                                        }
                                        r
                                    };
                                    if let Some(rev) = rev {
                                        schedule_debounced_scratchpad_flush(
                                            Rc::clone(&ui_rm),
                                            Rc::clone(&ctrl_rm),
                                            rev,
                                        );
                                    }
                                })
                                .child(text("×").text_size(font_px).text_color(theme.text_muted)),
                        ),
                );
            }
            for (ix, f) in active_files.iter().enumerate() {
                let rm_path = f.path.clone();
                let ctrl_rm = Rc::clone(&ctrl);
                let ui_rm = Rc::clone(&cx_dyn.store);
                att_row = att_row.child(
                    view()
                        .test_id(&format!("scratchpad-ed-file-{ix}"))
                        .h(px(30.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(f.display_name()))
                                .text_size(font_px)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(
                            view()
                                .test_id(&format!("scratchpad-ed-file-rm-{ix}"))
                                .w(px(24.))
                                .h(px(24.))
                                .rounded(theme.r_chip)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_press(move || {
                                    let rev = {
                                        let mut guard = ctrl_rm.borrow_mut();
                                        let r = guard
                                            .scratchpad
                                            .remove_file_from_active(&rm_path, now_epoch_ms());
                                        if r.is_some() {
                                            guard.bump_scratchpad();
                                        }
                                        r
                                    };
                                    if let Some(rev) = rev {
                                        schedule_debounced_scratchpad_flush(
                                            Rc::clone(&ui_rm),
                                            Rc::clone(&ctrl_rm),
                                            rev,
                                        );
                                    }
                                })
                                .child(text("×").text_size(font_px).text_color(theme.text_muted)),
                        ),
                );
            }
            editor_card = editor_card.child(att_row);
        }

        let active_id_quote = active_id_for_actions.clone();
        let active_id_send = active_id_for_actions.clone();

        editor_card = editor_card
            .child(
                view()
                    .px(px(10.))
                    .py(px(8.))
                    .min_h(px(96.))
                    .max_h(px(200.))
                    .child(
                        input()
                            .test_id("input-scratchpad-editor")
                            .w_full()
                            .min_h(px(84.))
                            .multiline(true)
                            .value(active_content)
                            .placeholder("随手记下待发指令、截图或文件附件…（实时自动保存，不会自动发送）")
                            .placeholder_color(theme.text_faint)
                            .text_size(font_px)
                            .line_height(px(24.))
                            .text_color(theme.text)
                            .on_composition_change(move |comp: &Composition| {
                                ctrl_ed_comp.borrow_mut().scratchpad.editor_composing =
                                    comp.composing;
                            })
                            .on_change(move |val: &str| {
                                let rev = {
                                    let mut guard = ctrl_ed_chg.borrow_mut();
                                    let r = guard
                                        .scratchpad
                                        .edit_active_content(val.to_owned(), now_epoch_ms());
                                    if r.is_some() {
                                        guard.bump_scratchpad();
                                    }
                                    r
                                };
                                if let Some(rev) = rev {
                                    schedule_debounced_scratchpad_flush(
                                        Rc::clone(&ui_ed_chg),
                                        Rc::clone(&ctrl_ed_chg),
                                        rev,
                                    );
                                }
                            })
                            .on_paste(move |ev: &PasteEvent| {
                                let (added, err, rev) = {
                                    let mut guard = ctrl_ed_paste.borrow_mut();
                                    if guard.scratchpad.editor_composing {
                                        return;
                                    }
                                    let (a, e) =
                                        guard.scratchpad.ingest_paste_event(ev, now_epoch_ms());
                                    let r = (a > 0).then_some(guard.scratchpad.edit_revision);
                                    if a > 0 {
                                        guard.bump_scratchpad();
                                    }
                                    (a, e, r)
                                };
                                if let Some(err) = err {
                                    show_aux_toast(&ui_ed_paste, ToastTone::Error, err);
                                }
                                if added > 0
                                    && let Some(rev) = rev
                                {
                                    schedule_debounced_scratchpad_flush(
                                        Rc::clone(&ui_ed_paste),
                                        Rc::clone(&ctrl_ed_paste),
                                        rev,
                                    );
                                }
                            }),
                    ),
            )
            .child(
                view()
                    .test_id("scratchpad-editor-toolbar")
                    .px(px(8.))
                    .py(px(7.))
                    .border_t_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        view()
                            .test_id("btn-scratchpad-attach")
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                            .flex()
                            .items_center()
                            .on_press(move || {
                                if try_os().is_none() {
                                    return;
                                }
                                let ctrl_pick = Rc::clone(&ctrl_attach);
                                let ui_pick = Rc::clone(&ui_attach);
                                let stable_owner =
                                    resolve_scratchpad_save_owner(&ui_attach, &ctrl_attach.borrow());
                                let _ = stable_owner.run(move || {
                                    spawn(async move {
                                        let Ok(paths) = file_dialog()
                                            .title("选择要添加到草稿纸的图片或文件")
                                            .open_files()
                                            .await
                                        else {
                                            return;
                                        };
                                        if paths.is_empty() {
                                            return;
                                        }
                                        let (added, err, rev) = {
                                            let mut guard = ctrl_pick.borrow_mut();
                                            let (a, e) = guard
                                                .scratchpad
                                                .ingest_paths(&paths, now_epoch_ms());
                                            let r = (a > 0).then_some(guard.scratchpad.edit_revision);
                                            if a > 0 {
                                                guard.bump_scratchpad();
                                            }
                                            (a, e, r)
                                        };
                                        if let Some(err) = err {
                                            let _ = show_aux_toast(&ui_pick, ToastTone::Error, err);
                                        }
                                        if added > 0
                                            && let Some(rev) = rev
                                        {
                                            schedule_debounced_scratchpad_flush(
                                                Rc::clone(&ui_pick),
                                                Rc::clone(&ctrl_pick),
                                                rev,
                                            );
                                        }
                                    })
                                });
                            })
                            .child(
                                text("+ 附件")
                                    .text_size(font_px)
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .when(editor_has_content, |bar| {
                        bar.child(
                            view()
                                .test_id("btn-scratchpad-clear")
                                .h(px(32.))
                                .px(px(8.))
                                .rounded(theme.r_control)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    let rev = {
                                        let mut guard = ctrl_clear.borrow_mut();
                                        let r = guard.scratchpad.clear_active_note(now_epoch_ms());
                                        if r.is_some() {
                                            guard.bump_scratchpad();
                                        }
                                        r
                                    };
                                    if let Some(rev) = rev {
                                        schedule_debounced_scratchpad_flush(
                                            Rc::clone(&ui_clear),
                                            Rc::clone(&ctrl_clear),
                                            rev,
                                        );
                                    }
                                })
                                .child(
                                    text("清空")
                                        .text_size(font_px)
                                        .text_color(theme.text_muted),
                                ),
                        )
                    })
                    .child(view().flex_1())
                    .child(
                        view()
                            .test_id("btn-scratchpad-quote-active")
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .border_1()
                            .border_color(theme.line)
                            .when(editor_has_content, |btn| {
                                btn.cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_press(move || {
                                        let Some(ref id) = active_id_quote else {
                                            return;
                                        };
                                        let target = BtwOwnerScope::from_store(
                                            &cx_quote_active.store.model.borrow(),
                                        )
                                        .draft_target;
                                        let intent = ctrl_quote_active
                                            .borrow_mut()
                                            .scratchpad
                                            .build_quote_note_intent(id, target);
                                        if let Some(intent) = intent {
                                            cx_quote_active.dispatch(intent);
                                            show_aux_toast(
                                                &cx_quote_active.store,
                                                ToastTone::Success,
                                                "已将草稿作为引用加入当前会话输入框",
                                            );
                                        }
                                    })
                            })
                            .when(!editor_has_content, |btn| btn.opacity(0.45))
                            .flex()
                            .items_center()
                            .child(
                                text("引用")
                                    .text_size(font_px)
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .child(
                        view()
                            .test_id("btn-scratchpad-send-active")
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(if editor_has_content {
                                theme.brand.opacity(0.18)
                            } else {
                                theme.raised
                            })
                            .border_1()
                            .border_color(if editor_has_content {
                                theme.brand.opacity(0.42)
                            } else {
                                theme.line
                            })
                            .when(editor_has_content, |btn| {
                                btn.cursor_pointer()
                                    .hover({
                                        let b = theme.brand.opacity(0.28);
                                        move |s| s.bg(b)
                                    })
                                    .on_press(move || {
                                        let Some(ref id) = active_id_send else {
                                            return;
                                        };
                                        dispatch_send_note_action(
                                            &cx_send_active,
                                            Rc::clone(&ctrl_send_active),
                                            id,
                                        );
                                    })
                            })
                            .when(!editor_has_content, |btn| btn.opacity(0.45))
                            .flex()
                            .items_center()
                            .child(
                                text("送到输入框")
                                    .text_size(font_px)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if editor_has_content {
                                        theme.brand
                                    } else {
                                        theme.text_ghost
                                    }),
                            ),
                    )
                    .child(
                        view()
                            .test_id("btn-scratchpad-save-now")
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(if dirty { theme.brand } else { theme.raised })
                            .when(dirty, |btn| {
                                btn.cursor_pointer()
                                    .hover({
                                        let bg = theme.brand_hover;
                                        move |s| s.bg(bg)
                                    })
                                    .on_press(move || {
                                        let (outcome, conflict_open) = {
                                            let mut guard = ctrl_save_now.borrow_mut();
                                            let out =
                                                guard.scratchpad.flush_now(now_epoch_ms());
                                            let open =
                                                guard.scratchpad.has_any_conflict_open();
                                            guard.bump_scratchpad();
                                            (out, open)
                                        };
                                        sync_conflict_overlay_flag(&ui_save_now, conflict_open);
                                        match outcome {
                                            ScratchpadFlushOutcome::Saved { .. } => {
                                                show_aux_toast(
                                                    &ui_save_now,
                                                    ToastTone::Success,
                                                    "已保存到全局草稿纸",
                                                );
                                            }
                                            ScratchpadFlushOutcome::ExternalConflictDetected => {
                                                show_aux_toast(
                                                    &ui_save_now,
                                                    ToastTone::Warning,
                                                    "检测到磁盘外部修改，请选择保留本地或重新加载磁盘",
                                                );
                                            }
                                            ScratchpadFlushOutcome::Error(err) => {
                                                show_aux_toast(
                                                    &ui_save_now,
                                                    ToastTone::Error,
                                                    err,
                                                );
                                            }
                                            ScratchpadFlushOutcome::NotDue => {}
                                        }
                                    })
                            })
                            .flex()
                            .items_center()
                            .child(
                                text("保存")
                                    .text_size(font_px)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if dirty {
                                        theme.brand_fg
                                    } else {
                                        theme.text_ghost
                                    }),
                            ),
                    ),
            );

        // Search row
        let ctrl_search = Rc::clone(&ctrl);
        let search_row = view()
            .test_id("scratchpad-list-header")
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
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        input()
                            .test_id("input-scratchpad-search")
                            .flex_1()
                            .min_w(px(0.))
                            .value(search_query)
                            .placeholder("筛选全局草稿…")
                            .placeholder_color(theme.text_faint)
                            .text_size(font_px)
                            .text_color(theme.text)
                            .on_change(move |val: &str| {
                                let mut guard = ctrl_search.borrow_mut();
                                guard.scratchpad.search_query = val.to_owned();
                                guard.bump_scratchpad();
                            }),
                    ),
            )
            .child(
                text(SharedString::from(format!("共 {total_count} 条")))
                    .text_size(font_px)
                    .text_color(theme.text_faint)
                    .flex_shrink_0(),
            );

        // Scrollable note list
        let mut list_scroll = scroll()
            .test_id("scratchpad-drafts-scroll")
            .flex_1()
            .min_h(px(0.))
            .px(px(14.))
            .pb(px(16.))
            .pt(px(8.))
            .flex()
            .flex_col()
            .gap(px(10.));

        if filtered.is_empty() {
            list_scroll = list_scroll.child(
                view()
                    .py(px(24.))
                    .px(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        text("没有匹配当前筛选条件的草稿")
                            .text_size(font_px)
                            .text_color(theme.text_faint),
                    ),
            );
        } else {
            for (ix, note) in filtered.into_iter().enumerate() {
                let is_active = active_note_id.as_deref() == Some(note.id.as_str());
                let note_has_content = !note.is_empty();
                let note_has_text = !note.content.trim().is_empty();
                let title_str = note.display_title();
                let time_label = format_scratchpad_relative_time(note.updated_at_ms, now_ms);
                let source_label = note
                    .source_thread_title
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("全局草稿纸")
                    .to_owned();
                let body_preview = if note.content.trim().is_empty() {
                    if note.attachment_count() > 0 {
                        format!("（{} 个附件草稿）", note.attachment_count())
                    } else {
                        "（空白草稿）".to_owned()
                    }
                } else {
                    truncate_chars_ellipsis(note.content.trim(), 140)
                };

                let select_id = note.id.clone();
                let ctrl_sel = Rc::clone(&ctrl);

                let send_id = note.id.clone();
                let ctrl_send = Rc::clone(&ctrl);
                let cx_send = cx_dyn.clone();

                let quote_id = note.id.clone();
                let ctrl_quote = Rc::clone(&ctrl);
                let cx_quote = cx_dyn.clone();

                let rename_id = note.id.clone();
                let ctrl_rn = Rc::clone(&ctrl);

                let del_id = note.id.clone();
                let ctrl_del = Rc::clone(&ctrl);
                let ui_del = Rc::clone(&cx_dyn.store);

                list_scroll = list_scroll.child(
                    view()
                        .key(SharedString::from(note.id.clone()))
                        .test_id(&format!("scratchpad-draft-card-{ix}"))
                        .flex_shrink_0()
                        .p(px(12.))
                        .rounded(px(12.))
                        .bg(theme.raised)
                        .border_1()
                        .border_color(if is_active {
                            theme.brand.opacity(0.60)
                        } else {
                            theme.line
                        })
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            view()
                                .test_id(&format!("btn-scratchpad-select-{ix}"))
                                .cursor_pointer()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .on_press(move || {
                                    let mut guard = ctrl_sel.borrow_mut();
                                    if guard.scratchpad.select_note(&select_id) {
                                        guard.bump_scratchpad();
                                    }
                                })
                                .child(
                                    view()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.))
                                        .child(
                                            text(SharedString::from(title_str))
                                                .text_size(font_px)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.text)
                                                .truncate(),
                                        )
                                        .when(is_active, |row| {
                                            row.child(
                                                text("当前")
                                                    .text_size(font_px)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.brand)
                                                    .flex_shrink_0(),
                                            )
                                        }),
                                )
                                .child(
                                    text(SharedString::from(body_preview))
                                        .text_size(font_px)
                                        .text_color(theme.text_muted)
                                        .whitespace_normal(),
                                )
                                .child(
                                    text(SharedString::from(format!(
                                        "{time_label} · {source_label}"
                                    )))
                                    .text_size(font_px)
                                    .text_color(theme.text_faint)
                                    .truncate(),
                                ),
                        )
                        .child(
                            view()
                                .pt(px(6.))
                                .border_t_1()
                                .border_color(theme.line)
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    view()
                                        .test_id(&format!("btn-scratchpad-send-{ix}"))
                                        .h(px(32.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(if note_has_content {
                                            theme.brand.opacity(0.16)
                                        } else {
                                            theme.inset
                                        })
                                        .border_1()
                                        .border_color(if note_has_content {
                                            theme.brand.opacity(0.35)
                                        } else {
                                            theme.line
                                        })
                                        .when(note_has_content, |btn| {
                                            btn.cursor_pointer()
                                                .hover({
                                                    let bg = theme.brand.opacity(0.24);
                                                    move |s| s.bg(bg)
                                                })
                                                .on_press(move || {
                                                    dispatch_send_note_action(
                                                        &cx_send,
                                                        Rc::clone(&ctrl_send),
                                                        &send_id,
                                                    );
                                                })
                                        })
                                        .when(!note_has_content, |btn| btn.opacity(0.45))
                                        .flex()
                                        .items_center()
                                        .child(
                                            text("送到主输入框")
                                                .text_size(font_px)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if note_has_content {
                                                    theme.brand
                                                } else {
                                                    theme.text_ghost
                                                }),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id(&format!("btn-scratchpad-quote-{ix}"))
                                        .h(px(32.))
                                        .px(px(8.))
                                        .rounded(theme.r_control)
                                        .when(note_has_text, |btn| {
                                            btn.cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .on_press(move || {
                                                    let target = BtwOwnerScope::from_store(
                                                        &cx_quote.store.model.borrow(),
                                                    )
                                                    .draft_target;
                                                    let intent = ctrl_quote
                                                        .borrow_mut()
                                                        .scratchpad
                                                        .build_quote_note_intent(&quote_id, target);
                                                    if let Some(intent) = intent {
                                                        cx_quote.dispatch(intent);
                                                        show_aux_toast(
                                                            &cx_quote.store,
                                                            ToastTone::Success,
                                                            "已将草稿作为引用加入当前会话输入框",
                                                        );
                                                    }
                                                })
                                        })
                                        .when(!note_has_text, |btn| btn.opacity(0.45))
                                        .flex()
                                        .items_center()
                                        .child(
                                            text("引用")
                                                .text_size(font_px)
                                                .text_color(if note_has_text {
                                                    theme.text_muted
                                                } else {
                                                    theme.text_ghost
                                                }),
                                        ),
                                )
                                .child(view().flex_1())
                                .child(
                                    view()
                                        .test_id(&format!("btn-scratchpad-rename-{ix}"))
                                        .h(px(32.))
                                        .px(px(8.))
                                        .rounded(theme.r_control)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            let mut guard = ctrl_rn.borrow_mut();
                                            let _ = guard.scratchpad.select_note(&rename_id);
                                            if guard.scratchpad.begin_rename(&rename_id) {
                                                guard.bump_scratchpad();
                                            }
                                        })
                                        .child(
                                            text("重命名")
                                                .text_size(font_px)
                                                .text_color(theme.text_muted),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id(&format!("btn-scratchpad-delete-{ix}"))
                                        .h(px(32.))
                                        .px(px(8.))
                                        .rounded(theme.r_control)
                                        .cursor_pointer()
                                        .hover({
                                            let bg = theme.bad.opacity(0.14);
                                            move |s| s.bg(bg)
                                        })
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            let rev = {
                                                let mut guard = ctrl_del.borrow_mut();
                                                let ok = guard
                                                    .scratchpad
                                                    .delete_note(&del_id, now_epoch_ms());
                                                guard.bump_scratchpad();
                                                ok.then_some(guard.scratchpad.edit_revision)
                                            };
                                            if let Some(rev) = rev {
                                                show_aux_toast(
                                                    &ui_del,
                                                    ToastTone::Info,
                                                    "已删除草稿",
                                                );
                                                schedule_debounced_scratchpad_flush(
                                                    Rc::clone(&ui_del),
                                                    Rc::clone(&ctrl_del),
                                                    rev,
                                                );
                                            }
                                        })
                                        .child(
                                            text("删除").text_size(font_px).text_color(theme.bad),
                                        ),
                                ),
                        ),
                );
            }
        }

        // Optional 3-way main-composer send conflict modal mounted on top-level `overlay()`
        let send_conflict_modal: Option<AnyElement> = send_conflict.map(|conflict| {
            render_scratchpad_send_conflict_overlay(&cx_dyn, &theme, Rc::clone(&ctrl), conflict)
        });

        view()
            .test_id("right-panel-scratchpad-tab")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                view()
                    .flex_shrink_0()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(scope_bar)
                    .when_some(external_conflict_banner, |col, banner| col.child(banner))
                    .child(editor_card)
                    .child(search_row),
            )
            .child(list_scroll)
            .when_some(send_conflict_modal, |root, modal| root.child(modal))
            .into_element()
    })
    .into_element()
}

/// Sends `note_id` to the active composer target: applies directly (clearing composer extras such
/// as confirmed slash commands via `cx.clear_composer_extras`, `P1-11`) when the target is empty,
/// or opens the 3-way conflict confirmation modal when any text, attachment, annotation, reference,
/// or confirmed slash command is present.
///
/// Returns `true` when applied directly, `false` when conflict confirmation was opened or skipped.
pub fn execute_send_note_to_composer(
    cx: &FeatureCtx,
    ctrl: &Rc<std::cell::RefCell<super::AuxController>>,
    note_id: &str,
) -> bool {
    let target = BtwOwnerScope::from_store(&cx.store.model.borrow()).draft_target;
    let draft_key = draft_key_for_target(&cx.store, &target);
    let composer = ComposerContentSnapshot::capture_for_target(&cx.store, &target);
    let (intents, conflict_open, rev) = {
        let mut guard = ctrl.borrow_mut();
        let intents = guard.scratchpad.request_send_note_to_composer(
            note_id,
            &composer,
            target,
            now_epoch_ms(),
        );
        let open = guard.scratchpad.has_any_conflict_open();
        let rev = guard.scratchpad.edit_revision;
        guard.bump_scratchpad();
        (intents, open, rev)
    };
    sync_conflict_overlay_flag(&cx.store, conflict_open);
    if let Some(intents) = intents {
        for intent in intents {
            cx.dispatch(intent);
        }
        cx.clear_composer_extras(&draft_key);
        let _ = show_aux_toast(
            &cx.store,
            ToastTone::Success,
            "已送入主输入框（待手动发送），草稿已从列表移除",
        );
        schedule_debounced_scratchpad_flush(Rc::clone(&cx.store), Rc::clone(ctrl), rev);
        true
    } else {
        false
    }
}

fn dispatch_send_note_action(
    cx: &FeatureCtx,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    note_id: &str,
) {
    let _ = execute_send_note_to_composer(cx, &ctrl, note_id);
}

fn render_scratchpad_send_conflict_overlay(
    cx: &FeatureCtx,
    theme: &NshTheme,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    conflict: ScratchpadSendConflictState,
) -> AnyElement {
    let font_px = ui_font_size(theme);
    let hover_bg = theme.hover;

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
        let label = conflict
            .composer_confirmed_slash_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|cmd| format!("已确认命令 {cmd}"))
            .unwrap_or_else(|| "1 个已确认命令".to_owned());
        meta_parts.push(label);
    }
    let meta_summary = meta_parts.join(" · ");
    let non_persistable_warning = conflict.non_persistable_warning();
    let has_savable = conflict.composer_has_savable_content;

    let ctrl_save_rep = Rc::clone(&ctrl);
    let cx_save_rep = cx.clone();
    let ctrl_direct = Rc::clone(&ctrl);
    let cx_direct = cx.clone();
    let ctrl_cancel = Rc::clone(&ctrl);
    let ui_cancel = Rc::clone(&cx.store);

    overlay()
        .test_id("scratchpad-conflict-modal-backdrop")
        .child(
            view()
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .flex()
                .items_center()
                .justify_center()
                .pointer_events(PointerEvents::Auto)
                .child(
                    view()
                        .test_id("scratchpad-conflict-modal-card")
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
                        .child(
                            text("主输入框已有未发送内容")
                                .text_size(px(theme.typo.prose_size.max(SCRATCHPAD_MIN_UI_FONT_PX)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text("将所选草稿送入主输入框会替换当前待发送内容，请选择处理方式：")
                                .text_size(font_px)
                                .text_color(theme.text_muted)
                                .whitespace_normal(),
                        )
                        .child(
                            view()
                                .p(px(10.))
                                .rounded(theme.r_md)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    text("当前主输入框内容预览：")
                                        .text_size(font_px)
                                        .text_color(theme.text_faint),
                                )
                                .child(
                                    text(SharedString::from(conflict.composer_text_preview))
                                        .text_size(font_px)
                                        .text_color(theme.text)
                                        .whitespace_normal(),
                                )
                                .when(!meta_summary.is_empty(), |box_el| {
                                    box_el.child(
                                        text(SharedString::from(meta_summary))
                                            .text_size(font_px)
                                            .text_color(theme.text_muted),
                                    )
                                }),
                        )
                        .when_some(non_persistable_warning, |card, warn| {
                            card.child(
                                view()
                                    .test_id("scratchpad-conflict-non-persistable-warning")
                                    .p(px(10.))
                                    .rounded(theme.r_md)
                                    .bg(theme.caution.opacity(0.14))
                                    .border_1()
                                    .border_color(theme.caution.opacity(0.45))
                                    .child(
                                        text(SharedString::from(warn))
                                            .text_size(font_px)
                                            .text_color(theme.text)
                                            .whitespace_normal(),
                                    ),
                            )
                        })
                        .child(
                            view()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .when(has_savable, |actions| {
                                    actions.child(
                                        view()
                                            .test_id("btn-scratchpad-conflict-save-replace")
                                            .h(px(40.))
                                            .w_full()
                                            .rounded(theme.r_md)
                                            .bg(theme.brand)
                                            .cursor_pointer()
                                            .hover({
                                                let bg = theme.brand_hover;
                                                move |s| s.bg(bg)
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_press(move || {
                                                apply_send_conflict_choice(
                                                    &cx_save_rep,
                                                    Rc::clone(&ctrl_save_rep),
                                                    ScratchpadConflictResolution::SaveCurrentAndReplace,
                                                );
                                            })
                                            .child(
                                                text("保存当前内容为草稿并替换（推荐）")
                                                    .text_size(font_px)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.brand_fg),
                                            ),
                                    )
                                })
                                .child(
                                    view()
                                        .test_id("btn-scratchpad-conflict-direct-replace")
                                        .h(px(38.))
                                        .w_full()
                                        .rounded(theme.r_md)
                                        .bg(theme.raised)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover({
                                            let bg = theme.bad.opacity(0.14);
                                            move |s| s.bg(bg)
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_press(move || {
                                            apply_send_conflict_choice(
                                                &cx_direct,
                                                Rc::clone(&ctrl_direct),
                                                ScratchpadConflictResolution::DirectReplace,
                                            );
                                        })
                                        .child(
                                            text(if has_savable {
                                                "直接替换（丢弃当前输入框内容）"
                                            } else {
                                                "直接替换（移除当前命令、批注或引用）"
                                            })
                                            .text_size(font_px)
                                            .text_color(theme.bad),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id("btn-scratchpad-conflict-cancel")
                                        .h(px(36.))
                                        .w_full()
                                        .rounded(theme.r_md)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_press(move || {
                                            let open = {
                                                let mut guard = ctrl_cancel.borrow_mut();
                                                guard.scratchpad.send_conflict = None;
                                                guard.bump_scratchpad();
                                                guard.scratchpad.has_any_conflict_open()
                                            };
                                            sync_conflict_overlay_flag(&ui_cancel, open);
                                        })
                                        .child(
                                            text("取消 (Esc)")
                                                .text_size(font_px)
                                                .text_color(theme.text_muted),
                                        ),
                                ),
                        ),
                ),
        )
        .into_element()
}

/// Resolves the open 3-way Scratchpad send conflict modal with full active-session drift guard
/// and `cx.clear_composer_extras(&draft_key)` cleanup (`P1-11`).
///
/// Returns `true` if replacement was committed, `false` if cancelled or aborted due to session switch.
pub fn execute_send_conflict_resolution(
    cx: &FeatureCtx,
    ctrl: &Rc<std::cell::RefCell<super::AuxController>>,
    resolution: ScratchpadConflictResolution,
) -> bool {
    let conflict_target = ctrl
        .borrow()
        .scratchpad
        .send_conflict
        .as_ref()
        .map(|c| c.target.clone());
    let Some(target) = conflict_target else {
        return false;
    };

    if resolution == ScratchpadConflictResolution::Cancel {
        let open = {
            let mut guard = ctrl.borrow_mut();
            guard.scratchpad.send_conflict = None;
            guard.bump_scratchpad();
            guard.scratchpad.has_any_conflict_open()
        };
        sync_conflict_overlay_flag(&cx.store, open);
        return false;
    }

    // P1-11: if the active session switched while the conflict modal was open, abort safely and
    // preserve BOTH the original target draft and the scratchpad note completely untouched.
    let current_target = BtwOwnerScope::from_store(&cx.store.model.borrow()).draft_target;
    if current_target != target {
        let open = {
            let mut guard = ctrl.borrow_mut();
            guard.scratchpad.send_conflict = None;
            guard.bump_scratchpad();
            guard.scratchpad.has_any_conflict_open()
        };
        sync_conflict_overlay_flag(&cx.store, open);
        let _ = show_aux_toast(
            &cx.store,
            ToastTone::Warning,
            "活动会话已切换，已取消替换并完整保留原目标草稿与草稿纸笔记",
        );
        return false;
    }

    let draft_key = draft_key_for_target(&cx.store, &target);
    let composer = ComposerContentSnapshot::capture_for_target(&cx.store, &target);
    let had_non_persistable = composer.has_non_persistable_items();
    let source_title = cx
        .store
        .model
        .borrow()
        .active_display_thread()
        .map(|t| t.title.clone())
        .filter(|t| !t.trim().is_empty());
    let (resolved, open, rev) = {
        let mut guard = ctrl.borrow_mut();
        let r = guard.scratchpad.resolve_send_conflict(
            resolution,
            &composer,
            source_title,
            now_epoch_ms(),
        );
        let open = guard.scratchpad.has_any_conflict_open();
        let rev = guard.scratchpad.edit_revision;
        guard.bump_scratchpad();
        (r, open, rev)
    };
    sync_conflict_overlay_flag(&cx.store, open);
    if let Some((intents, saved_prev)) = resolved {
        for intent in intents {
            cx.dispatch(intent);
        }
        // P1-11: always clear composer-local extras (confirmed slash command & config overrides)
        // on the replaced target so stale commands never leak into the new body.
        cx.clear_composer_extras(&draft_key);
        let msg = match (resolution, saved_prev, had_non_persistable) {
            (ScratchpadConflictResolution::SaveCurrentAndReplace, true, true) => {
                "已将可持久正文与附件存为草稿并替换（已确认命令、批注与引用已移除）"
            }
            (ScratchpadConflictResolution::SaveCurrentAndReplace, true, false) => {
                "已将原输入存为草稿，并替换为所选草稿"
            }
            (ScratchpadConflictResolution::SaveCurrentAndReplace, false, _) => {
                "已替换主输入框内容（原有命令、批注或引用无法转存，已移除）"
            }
            _ => "已直接替换主输入框内容",
        };
        let _ = show_aux_toast(&cx.store, ToastTone::Success, msg);
        schedule_debounced_scratchpad_flush(Rc::clone(&cx.store), Rc::clone(ctrl), rev);
        true
    } else {
        false
    }
}

fn apply_send_conflict_choice(
    cx: &FeatureCtx,
    ctrl: Rc<std::cell::RefCell<super::AuxController>>,
    resolution: ScratchpadConflictResolution,
) {
    let _ = execute_send_conflict_resolution(cx, &ctrl, resolution);
}
