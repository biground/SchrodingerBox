//! Global cross-workspace / cross-session scratchpad draft persistence (`WO-138`).

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::model::{FilePathAttachment, ImageAttachment};
use crate::store::{StoreError, WorkbenchDb};

/// One globally shared scratchpad draft persisted in SQLite (`global_scratchpad_drafts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalScratchpadDraft {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub images: Vec<ImageAttachment>,
    #[serde(default)]
    pub files: Vec<FilePathAttachment>,
    #[serde(default)]
    pub source_thread_title: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl GlobalScratchpadDraft {
    /// Returns `true` when the draft carries neither non-whitespace text nor any attachments.
    pub fn is_empty(&self) -> bool {
        self.content.trim().is_empty() && self.images.is_empty() && self.files.is_empty()
    }

    /// Total number of image + file attachments on this draft.
    pub fn attachment_count(&self) -> usize {
        self.images.len() + self.files.len()
    }

    /// Case-insensitive substring match across content, source thread title, and attachment names.
    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.content.to_ascii_lowercase().contains(&q) {
            return true;
        }
        if self
            .source_thread_title
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains(&q))
        {
            return true;
        }
        if self
            .images
            .iter()
            .any(|img| img.display_name().to_ascii_lowercase().contains(&q))
        {
            return true;
        }
        self.files.iter().any(|f| {
            f.display_name().to_ascii_lowercase().contains(&q)
                || f.path.to_ascii_lowercase().contains(&q)
        })
    }
}

impl WorkbenchDb {
    /// Lists all globally shared scratchpad drafts ordered newest-updated first.
    pub fn list_global_scratchpad_drafts(&self) -> Result<Vec<GlobalScratchpadDraft>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, content, images_json, files_json, source_thread_title, created_at_ms, updated_at_ms
             FROM global_scratchpad_drafts
             ORDER BY updated_at_ms DESC, created_at_ms DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let content: String = row.get(1)?;
            let images_json: String = row.get(2)?;
            let files_json: String = row.get(3)?;
            let source_thread_title: Option<String> = row.get(4)?;
            let created_at_ms: i64 = row.get(5)?;
            let updated_at_ms: i64 = row.get(6)?;
            Ok((
                id,
                content,
                images_json,
                files_json,
                source_thread_title,
                created_at_ms,
                updated_at_ms,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                content,
                images_json,
                files_json,
                source_thread_title,
                created_at_ms,
                updated_at_ms,
            ) = row?;
            let images: Vec<ImageAttachment> =
                serde_json::from_str(&images_json).unwrap_or_default();
            let files: Vec<FilePathAttachment> =
                serde_json::from_str(&files_json).unwrap_or_default();
            out.push(GlobalScratchpadDraft {
                id,
                content,
                images,
                files,
                source_thread_title,
                created_at_ms,
                updated_at_ms,
            });
        }
        Ok(out)
    }

    /// Inserts or updates a globally shared scratchpad draft.
    pub fn upsert_global_scratchpad_draft(
        &self,
        draft: &GlobalScratchpadDraft,
    ) -> Result<(), StoreError> {
        if draft.id.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "scratchpad draft id must not be empty".to_string(),
            ));
        }
        let images_json = serde_json::to_string(&draft.images)?;
        let files_json = serde_json::to_string(&draft.files)?;
        self.conn.execute(
            "INSERT INTO global_scratchpad_drafts
                (id, content, images_json, files_json, source_thread_title, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                content = excluded.content,
                images_json = excluded.images_json,
                files_json = excluded.files_json,
                source_thread_title = excluded.source_thread_title,
                updated_at_ms = excluded.updated_at_ms",
            params![
                draft.id,
                draft.content,
                images_json,
                files_json,
                draft.source_thread_title,
                draft.created_at_ms,
                draft.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    /// Deletes a globally shared scratchpad draft by ID. Returns `true` if a row was removed.
    pub fn delete_global_scratchpad_draft(&self, id: &str) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "DELETE FROM global_scratchpad_drafts WHERE id = ?1",
            params![id],
        )?;
        Ok(changed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::schema::CURRENT_SCHEMA_VERSION;

    fn sample_image(id: &str, name: &str) -> ImageAttachment {
        ImageAttachment {
            id: id.to_string(),
            rel_path: format!("attachments/{id}.png"),
            mime_type: "image/png".to_string(),
            byte_len: 1024,
            width: 320,
            height: 200,
            sha256: "abc123".to_string(),
            file_name: Some(name.to_string()),
        }
    }

    fn sample_file(path: &str) -> FilePathAttachment {
        FilePathAttachment {
            path: path.to_string(),
            is_dir: false,
        }
    }

    #[test]
    fn wo_138_global_scratchpad_sqlite_crud_roundtrip_and_ordering() {
        let db = WorkbenchDb::open_in_memory().expect("open in-memory db");
        assert_eq!(db.schema_version(), CURRENT_SCHEMA_VERSION);
        assert!(db.list_global_scratchpad_drafts().unwrap().is_empty());

        let d1 = GlobalScratchpadDraft {
            id: "draft-1".into(),
            content: "第一条草稿正文".into(),
            images: vec![sample_image("img-1", "wireframe.png")],
            files: vec![sample_file("crates/core/src/layout.rs")],
            source_thread_title: Some("WO-138 重构".into()),
            created_at_ms: 1_700_000_001_000,
            updated_at_ms: 1_700_000_001_000,
        };
        let d2 = GlobalScratchpadDraft {
            id: "draft-2".into(),
            content: "第二条草稿正文".into(),
            images: Vec::new(),
            files: Vec::new(),
            source_thread_title: None,
            created_at_ms: 1_700_000_002_000,
            updated_at_ms: 1_700_000_002_000,
        };

        db.upsert_global_scratchpad_draft(&d1).unwrap();
        db.upsert_global_scratchpad_draft(&d2).unwrap();

        let listed = db.list_global_scratchpad_drafts().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "draft-2");
        assert_eq!(listed[1], d1);
        assert_eq!(listed[1].attachment_count(), 2);
        assert!(listed[1].matches_query("wireframe"));
        assert!(listed[1].matches_query("layout.rs"));
        assert!(listed[1].matches_query("WO-138"));
        assert!(!listed[1].matches_query("nonexistent"));

        // Update d1 moves it to the top of the list (newest updated_at_ms).
        let mut d1_updated = d1.clone();
        d1_updated.content = "更新后的第一条草稿".into();
        d1_updated.updated_at_ms = 1_700_000_005_000;
        db.upsert_global_scratchpad_draft(&d1_updated).unwrap();

        let listed = db.list_global_scratchpad_drafts().unwrap();
        assert_eq!(listed[0].id, "draft-1");
        assert_eq!(listed[0].content, "更新后的第一条草稿");
        assert_eq!(listed[0].images.len(), 1);
        assert_eq!(listed[0].files.len(), 1);

        // Delete d2.
        assert!(db.delete_global_scratchpad_draft("draft-2").unwrap());
        assert!(!db.delete_global_scratchpad_draft("draft-2").unwrap());
        let listed = db.list_global_scratchpad_drafts().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "draft-1");
    }

    #[test]
    fn wo_138_global_scratchpad_file_db_persists_across_reopen() {
        let tmp = std::env::temp_dir().join(format!(
            "wb_wo138_scratchpad_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        let draft = GlobalScratchpadDraft {
            id: "persist-1".into(),
            content: "跨重启持久化测试".into(),
            images: vec![sample_image("img-p1", "shot.png")],
            files: vec![sample_file("README.md")],
            source_thread_title: Some("全局测试会话".into()),
            created_at_ms: 1_700_000_100_000,
            updated_at_ms: 1_700_000_100_000,
        };

        {
            let db = WorkbenchDb::open(&tmp).expect("open file db");
            db.upsert_global_scratchpad_draft(&draft).unwrap();
        }
        {
            let db = WorkbenchDb::open(&tmp).expect("reopen file db");
            let listed = db.list_global_scratchpad_drafts().unwrap();
            assert_eq!(listed, vec![draft]);
        }

        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(tmp.with_extension("db-wal"));
        let _ = std::fs::remove_file(tmp.with_extension("db-shm"));
    }
}
