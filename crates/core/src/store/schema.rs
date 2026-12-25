//! SQLite schema definition, WAL/foreign-key PRAGMA configuration, and versioned migrations
//! for M1-02 local persistence.

use rusqlite::{Connection, Transaction};

/// Current SQLite schema migration version.
pub const CURRENT_SCHEMA_VERSION: i64 = 21;

const MIGRATION_001_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE COLLATE NOCASE,
    short_badge TEXT NOT NULL,
    last_active_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_projects_last_active
    ON projects (last_active_at_ms DESC);

CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    harness TEXT NOT NULL,
    native_session_id TEXT,
    model_id TEXT,
    thinking_level TEXT,
    status_kind TEXT NOT NULL,
    status_summary TEXT,
    pending_interactions_json TEXT NOT NULL DEFAULT '[]',
    pending_count INTEGER NOT NULL DEFAULT 0,
    elapsed_secs INTEGER,
    context_used_tokens INTEGER,
    context_window_tokens INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_threads_project_updated
    ON threads (project_id, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_threads_updated
    ON threads (updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_threads_pending_updated
    ON threads (pending_count, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_threads_title
    ON threads (title COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS transcript_items (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    item_seq INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    item_kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (thread_id, item_seq),
    UNIQUE (thread_id, item_id)
);
CREATE INDEX IF NOT EXISTS idx_transcript_items_thread_item_id
    ON transcript_items (thread_id, item_id);

CREATE TABLE IF NOT EXISTS payload_blobs (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    line_count INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (thread_id, item_id)
);
CREATE INDEX IF NOT EXISTS idx_payload_blobs_thread
    ON payload_blobs (thread_id);

CREATE TABLE IF NOT EXISTS event_journal (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT REFERENCES threads(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_event_journal_thread_seq
    ON event_journal (thread_id, seq);

CREATE TABLE IF NOT EXISTS drafts (
    draft_key TEXT PRIMARY KEY,
    text TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
"#;

const MIGRATION_002_SQL: &str = r#"
ALTER TABLE threads ADD COLUMN turn_changes_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE threads ADD COLUMN has_unread_changes INTEGER NOT NULL DEFAULT 0;
"#;

const MIGRATION_003_SQL: &str = r#"
ALTER TABLE threads ADD COLUMN native_session_file TEXT;
"#;

const MIGRATION_004_SQL: &str = r#"
ALTER TABLE threads ADD COLUMN parent_thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL;
ALTER TABLE threads ADD COLUMN delegation_request_id TEXT;
CREATE INDEX IF NOT EXISTS idx_threads_parent
    ON threads (parent_thread_id, updated_at_ms DESC);

ALTER TABLE drafts ADD COLUMN version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE drafts ADD COLUMN references_json TEXT NOT NULL DEFAULT '[]';

CREATE TABLE IF NOT EXISTS delegation_requests (
    id TEXT PRIMARY KEY,
    caller_principal TEXT NOT NULL,
    request_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    parent_thread_id TEXT,
    child_thread_id TEXT,
    target_host_id TEXT,
    workspace_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    phase TEXT NOT NULL,
    native_acceptance_json TEXT,
    result_cursor_seq INTEGER,
    error_message TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (caller_principal, request_id)
);
CREATE INDEX IF NOT EXISTS idx_delegation_requests_phase_updated
    ON delegation_requests (phase, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_delegation_requests_parent
    ON delegation_requests (parent_thread_id, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_delegation_requests_child
    ON delegation_requests (child_thread_id);
"#;

const MIGRATION_005_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS delegation_watches (
    id TEXT PRIMARY KEY,
    delegation_request_id TEXT,
    target_thread_id TEXT NOT NULL,
    target_host_id TEXT,
    notify_thread_id TEXT NOT NULL,
    state TEXT NOT NULL,
    terminal_outcome TEXT,
    result_cursor_seq INTEGER,
    failure_reason TEXT,
    delivery_acceptance_json TEXT,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_delegation_watches_target_state
    ON delegation_watches (target_thread_id, state);
CREATE INDEX IF NOT EXISTS idx_delegation_watches_notify_state
    ON delegation_watches (notify_thread_id, state, created_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_delegation_watches_state_expires
    ON delegation_watches (state, expires_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_delegation_watches_delegation
    ON delegation_watches (delegation_request_id);
"#;

const MIGRATION_006_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS app_preferences (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
"#;

const MIGRATION_007_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS paired_peers (
    host_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    cert_sha256 TEXT NOT NULL UNIQUE,
    endpoints_json TEXT NOT NULL,
    relay_url TEXT,
    paired_at_ms INTEGER NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_paired_peers_revoked_updated
    ON paired_peers (revoked, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS shared_workspaces (
    shared_workspace_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL UNIQUE REFERENCES projects(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shared_workspaces_enabled
    ON shared_workspaces (enabled, updated_at_ms DESC);
"#;

const MIGRATION_008_SQL: &str = r#"
DROP TABLE IF EXISTS payload_blobs_v8;
CREATE TABLE payload_blobs_v8 (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    line_count INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (thread_id, item_id)
);
INSERT INTO payload_blobs_v8 (
    thread_id, item_id, kind, content, byte_len, line_count, updated_at_ms
)
SELECT
    thread_id, item_id, kind, content, byte_len, line_count, updated_at_ms
FROM payload_blobs;
DROP TABLE payload_blobs;
ALTER TABLE payload_blobs_v8 RENAME TO payload_blobs;
CREATE INDEX IF NOT EXISTS idx_payload_blobs_thread
    ON payload_blobs (thread_id);
"#;

const MIGRATION_009_SQL: &str = r#"
ALTER TABLE projects ADD COLUMN worktree_policy TEXT NOT NULL DEFAULT 'allow';
ALTER TABLE threads ADD COLUMN worktree_path TEXT;
ALTER TABLE threads ADD COLUMN worktree_branch TEXT;
ALTER TABLE threads ADD COLUMN worktree_base_ref TEXT;
ALTER TABLE delegation_requests ADD COLUMN worktree_branch TEXT;
ALTER TABLE delegation_requests ADD COLUMN worktree_base_ref TEXT;
ALTER TABLE delegation_requests ADD COLUMN worktree_path TEXT;
"#;

const MIGRATION_010_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS draft_attachments (
    draft_key TEXT NOT NULL REFERENCES drafts(draft_key) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    attachment_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    file_name TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (draft_key, ordinal),
    UNIQUE (draft_key, attachment_id)
);
CREATE INDEX IF NOT EXISTS idx_draft_attachments_key
    ON draft_attachments (draft_key, ordinal);

CREATE TABLE IF NOT EXISTS message_attachments (
    thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    attachment_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    file_name TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (thread_id, item_id, ordinal),
    UNIQUE (thread_id, item_id, attachment_id),
    FOREIGN KEY (thread_id, item_id) REFERENCES transcript_items(thread_id, item_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_message_attachments_thread_item
    ON message_attachments (thread_id, item_id, ordinal);
"#;

const MIGRATION_011_SQL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS transcript_fts USING fts5(
    thread_id UNINDEXED,
    item_seq UNINDEXED,
    item_id UNINDEXED,
    role UNINDEXED,
    content,
    tokenize = 'trigram'
);

CREATE TRIGGER IF NOT EXISTS trg_transcript_items_after_delete
AFTER DELETE ON transcript_items
BEGIN
    DELETE FROM transcript_fts WHERE rowid = OLD.rowid;
END;
"#;

const MIGRATION_012_SQL: &str = r#"
ALTER TABLE threads ADD COLUMN forked_from_thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL;
ALTER TABLE threads ADD COLUMN forked_from_item_seq INTEGER;
ALTER TABLE threads ADD COLUMN forked_from_title TEXT;
ALTER TABLE threads ADD COLUMN fork_mode TEXT;
CREATE INDEX IF NOT EXISTS idx_threads_forked_from
    ON threads (forked_from_thread_id, updated_at_ms DESC);

ALTER TABLE transcript_items ADD COLUMN native_message_id TEXT;
CREATE INDEX IF NOT EXISTS idx_transcript_items_native_msg
    ON transcript_items (thread_id, native_message_id);
"#;

const MIGRATION_013_SQL: &str = r#"
ALTER TABLE threads ADD COLUMN title_locked INTEGER NOT NULL DEFAULT 0;
ALTER TABLE threads ADD COLUMN archived_at_ms INTEGER;
CREATE INDEX IF NOT EXISTS idx_threads_archived_updated
    ON threads (archived_at_ms, updated_at_ms DESC);
"#;

const MIGRATION_016_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS peer_invites (
    invite_id TEXT PRIMARY KEY,
    secret_hash TEXT NOT NULL,
    issuer_host_id TEXT NOT NULL,
    issuer_fp TEXT NOT NULL,
    grant_snapshot_json TEXT NOT NULL,
    grant_digest TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    status TEXT NOT NULL,
    redeemed_peer_id TEXT,
    redeemed_fp TEXT,
    redeemed_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_peer_invites_status_expires
    ON peer_invites (status, expires_at_ms DESC);

CREATE TABLE IF NOT EXISTS peer_grants (
    peer_id TEXT PRIMARY KEY REFERENCES paired_peers(host_id) ON DELETE CASCADE,
    grant_id TEXT NOT NULL UNIQUE,
    bound_fp TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    source_invite_id TEXT,
    capabilities_json TEXT NOT NULL,
    allowed_harnesses_json TEXT NOT NULL,
    allowed_models_json TEXT NOT NULL,
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_peer_grants_updated
    ON peer_grants (updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS peer_grant_workspaces (
    grant_id TEXT NOT NULL REFERENCES peer_grants(grant_id) ON DELETE CASCADE,
    shared_workspace_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    root_identity TEXT NOT NULL,
    root_version INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (grant_id, shared_workspace_id)
);
CREATE INDEX IF NOT EXISTS idx_peer_grant_workspaces_sw
    ON peer_grant_workspaces (shared_workspace_id);
CREATE INDEX IF NOT EXISTS idx_peer_grant_workspaces_project
    ON peer_grant_workspaces (project_id);
"#;

const MIGRATION_017_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_event_subscriptions (
    subscription_id TEXT PRIMARY KEY,
    event_name TEXT NOT NULL,
    filter_json TEXT NOT NULL,
    callback_url TEXT NOT NULL,
    secret TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mcp_event_subscriptions_event_expires
    ON mcp_event_subscriptions (event_name, expires_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_mcp_event_subscriptions_expires
    ON mcp_event_subscriptions (expires_at_ms ASC);
"#;

const MIGRATION_018_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS global_scratchpad_drafts (
    id TEXT PRIMARY KEY,
    content TEXT NOT NULL DEFAULT '',
    images_json TEXT NOT NULL DEFAULT '[]',
    files_json TEXT NOT NULL DEFAULT '[]',
    source_thread_title TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_global_scratchpad_drafts_updated
    ON global_scratchpad_drafts (updated_at_ms DESC, created_at_ms DESC);
"#;

/// Applies WAL journal mode, foreign-key enforcement, and safe durability pragmas.
///
/// Returns the active SQLite journal mode reported by the engine (`"wal"` for file-backed DBs,
/// `"memory"` for in-memory DBs).
pub fn apply_pragmas(conn: &Connection) -> rusqlite::Result<String> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let journal_mode: String =
        conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "busy_timeout", 5000_i64)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(journal_mode.to_ascii_lowercase())
}

/// Ensures `schema_migrations` exists and applies all pending schema versions transactionally.
pub fn migrate(conn: &mut Connection, now_ms: i64) -> rusqlite::Result<i64> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at_ms INTEGER NOT NULL
        );",
    )?;

    let mut current: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;

    if current < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_001_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![1_i64, "001_initial_m1_schema", now_ms],
        )?;
        tx.commit()?;
        current = 1;
    }

    if current < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_002_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![2_i64, "002_turn_changes_and_unread_flag", now_ms],
        )?;
        tx.commit()?;
        current = 2;
    }

    if current < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_003_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![3_i64, "003_native_session_file", now_ms],
        )?;
        tx.commit()?;
        current = 3;
    }

    if current < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_004_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![4_i64, "004_delegation_state_machine_and_lineage", now_ms],
        )?;
        tx.commit()?;
        current = 4;
    }

    if current < 5 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_005_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![5_i64, "005_delegation_watches", now_ms],
        )?;
        tx.commit()?;
        current = 5;
    }

    if current < 6 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_006_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![6_i64, "006_app_preferences", now_ms],
        )?;
        tx.commit()?;
        current = 6;
    }

    if current < 7 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_007_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![7_i64, "007_paired_peers_and_shared_workspaces", now_ms],
        )?;
        tx.commit()?;
        current = 7;
    }

    if current < 8 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_008_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![8_i64, "008_payload_blobs_composite_pk", now_ms],
        )?;
        tx.commit()?;
        current = 8;
    }

    if current < 9 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_009_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                9_i64,
                "009_worktree_policy_and_thread_worktree_metadata",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 9;
    }

    if current < 10 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_010_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                10_i64,
                "010_local_image_attachment_indexes",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 10;
    }

    if current < 11 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_011_SQL)?;
        super::search::backfill_transcript_fts_in_tx(&tx)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                11_i64,
                "011_transcript_fts5_full_text_search",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 11;
    }

    if current < 12 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_012_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                12_i64,
                "012_thread_fork_metadata_and_native_message_id",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 12;
    }

    if current < 13 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_013_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                13_i64,
                "013_thread_title_lock_and_archive",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 13;
    }

    if current < 14 {
        let tx = conn.transaction()?;
        let has_permission_mode: bool = {
            let mut stmt = tx.prepare("PRAGMA table_info(threads)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut found = false;
            for name in rows {
                if name?.eq_ignore_ascii_case("permission_mode") {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_permission_mode {
            tx.execute_batch("ALTER TABLE threads ADD COLUMN permission_mode TEXT;")?;
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![14_i64, "014_thread_permission_mode", now_ms],
        )?;
        tx.commit()?;
        current = 14;
    }

    if current < 15 {
        let tx = conn.transaction()?;
        let has_usage_metrics_json: bool = {
            let mut stmt = tx.prepare("PRAGMA table_info(threads)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut found = false;
            for name in rows {
                if name?.eq_ignore_ascii_case("usage_metrics_json") {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_usage_metrics_json {
            tx.execute_batch("ALTER TABLE threads ADD COLUMN usage_metrics_json TEXT;")?;
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![15_i64, "015_thread_usage_metrics_json", now_ms],
        )?;
        tx.commit()?;
        current = 15;
    }

    if current < 16 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_016_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![16_i64, "016_peer_invites_and_grants", now_ms],
        )?;
        tx.commit()?;
        current = 16;
    }

    if current < 17 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_017_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![17_i64, "017_mcp_event_subscriptions", now_ms],
        )?;
        tx.commit()?;
        current = 17;
    }

    if current < 18 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_018_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![18_i64, "018_global_scratchpad_drafts", now_ms],
        )?;
        tx.commit()?;
        current = 18;
    }

    if current < 19 {
        let tx = conn.transaction()?;
        apply_migration_019_in_tx(&tx)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                19_i64,
                "019_thread_creation_origin_and_automation_keys",
                now_ms
            ],
        )?;
        tx.commit()?;
        current = 19;
    }

    if current < 20 {
        let tx = conn.transaction()?;
        apply_migration_020_in_tx(&tx)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![20_i64, "020_cross_harness_handoff_chain", now_ms],
        )?;
        tx.commit()?;
        current = 20;
    }

    if current < 21 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_021_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            rusqlite::params![21_i64, "021_system_scheduled_tasks", now_ms],
        )?;
        tx.commit()?;
        current = 21;
    }

    // Idempotently backfill `owner_pid` on development DBs created before R-1 (`WO-159`).
    if current >= 21 {
        let tx = conn.transaction()?;
        if !table_has_column(&tx, "scheduled_task_runs", "owner_pid")? {
            tx.execute(
                "ALTER TABLE scheduled_task_runs ADD COLUMN owner_pid INTEGER",
                [],
            )?;
        }
        tx.commit()?;
    }

    Ok(current)
}

const MIGRATION_021_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS scheduled_tasks (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    prompt TEXT NOT NULL,
    harness TEXT NOT NULL,
    model_id TEXT,
    thinking_level TEXT,
    permission_mode TEXT,
    schedule_kind TEXT NOT NULL,
    schedule_spec_json TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    next_run_at_ms INTEGER,
    last_run_id TEXT,
    last_thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
    last_run_status TEXT,
    last_run_at_ms INTEGER,
    last_finished_at_ms INTEGER,
    last_error TEXT,
    last_result_summary TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    os_scheduler_backend TEXT NOT NULL DEFAULT 'none',
    os_scheduler_task_id TEXT,
    os_sync_state TEXT NOT NULL DEFAULT 'pending',
    os_sync_error TEXT,
    os_synced_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_enabled_next
    ON scheduled_tasks (enabled, next_run_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_workspace
    ON scheduled_tasks (workspace_id, updated_at_ms DESC);

CREATE TABLE IF NOT EXISTS scheduled_task_runs (
    run_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    thread_id TEXT REFERENCES threads(id) ON DELETE SET NULL,
    trigger_source TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    error_summary TEXT,
    result_summary TEXT,
    owner_pid INTEGER
);
CREATE INDEX IF NOT EXISTS idx_scheduled_task_runs_task_started
    ON scheduled_task_runs (task_id, started_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_scheduled_task_runs_thread
    ON scheduled_task_runs (thread_id);
"#;

fn table_has_column(tx: &Transaction<'_>, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows {
        if name?.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Applies Schema v19 columns, indexes, and conservative historical `creation_origin` backfill
/// idempotently inside `tx` (`WO-142A`).
pub fn apply_migration_019_in_tx(tx: &Transaction<'_>) -> rusqlite::Result<usize> {
    if !table_has_column(tx, "threads", "creation_origin")? {
        tx.execute_batch(
            "ALTER TABLE threads ADD COLUMN creation_origin TEXT NOT NULL DEFAULT 'unknown';",
        )?;
    }
    if !table_has_column(tx, "threads", "automation_id")? {
        tx.execute_batch("ALTER TABLE threads ADD COLUMN automation_id TEXT;")?;
    }
    if !table_has_column(tx, "threads", "automation_run_id")? {
        tx.execute_batch("ALTER TABLE threads ADD COLUMN automation_run_id TEXT;")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_threads_creation_origin
            ON threads (creation_origin, updated_at_ms DESC);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_threads_project_automation_run
            ON threads (project_id, automation_id, automation_run_id)
            WHERE automation_id IS NOT NULL AND automation_run_id IS NOT NULL;",
    )?;
    backfill_thread_creation_origins_in_tx(tx)
}

/// Conservatively backfills `threads.creation_origin` ONLY for rows currently marked `unknown`
/// (or blank) without modifying `title`, `updated_at_ms`, `transcript_items`, `archived_at_ms`,
/// or existing parent/delegation lineage. Safe to execute repeatedly (strictly idempotent).
pub fn backfill_thread_creation_origins_in_tx(tx: &Transaction<'_>) -> rusqlite::Result<usize> {
    struct LegacyThreadCandidate {
        id: String,
        parent_thread_id: Option<String>,
        delegation_request_id: Option<String>,
        forked_from_thread_id: Option<String>,
        fork_mode: Option<String>,
        has_local_delegation_child: bool,
    }

    let candidates: Vec<LegacyThreadCandidate> = {
        let mut stmt = tx.prepare(
            "SELECT
                t.id,
                t.parent_thread_id,
                t.delegation_request_id,
                t.forked_from_thread_id,
                t.fork_mode,
                EXISTS(
                    SELECT 1 FROM delegation_requests dr
                    WHERE dr.target_host_id IS NULL
                      AND dr.child_thread_id = t.id
                )
             FROM threads t
             WHERE TRIM(COALESCE(t.creation_origin, '')) IN ('', 'unknown')
             ORDER BY t.id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(LegacyThreadCandidate {
                id: row.get(0)?,
                parent_thread_id: row.get(1)?,
                delegation_request_id: row.get(2)?,
                forked_from_thread_id: row.get(3)?,
                fork_mode: row.get(4)?,
                has_local_delegation_child: row.get::<_, i64>(5)? != 0,
            })
        })?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row?);
        }
        list
    };

    let mut journal_stmt = tx.prepare(
        "SELECT payload_json
         FROM event_journal
         WHERE thread_id = ?1 AND event_type = 'prompt.submitted'
         ORDER BY seq ASC",
    )?;
    let mut update_stmt = tx.prepare(
        "UPDATE threads
         SET creation_origin = ?1
         WHERE id = ?2 AND TRIM(COALESCE(creation_origin, '')) IN ('', 'unknown')",
    )?;

    let mut updated = 0usize;
    for cand in candidates {
        let has_parent = cand
            .parent_thread_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_delegation_id = cand
            .delegation_request_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        // Priority 1 & 2: Explicit local parent edge, delegation_request_id, or local child record.
        if has_parent || has_delegation_id || cand.has_local_delegation_child {
            updated += update_stmt.execute(rusqlite::params!["delegated", cand.id])?;
            continue;
        }

        // Inspect unique `prompt.submitted` creation event (if unambiguous and valid JSON).
        let mut creation_event_origin: Option<&'static str> = None;
        let mut creation_event_count = 0usize;
        let mut malformed_creation_evidence = false;
        let payloads = journal_stmt.query_map(rusqlite::params![&cand.id], |row| {
            row.get::<_, String>(0)
        })?;
        for raw_res in payloads {
            let raw = raw_res?;
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                malformed_creation_evidence = true;
                break;
            };
            if val.get("created_new_thread").and_then(|v| v.as_bool()) != Some(true) {
                continue;
            }
            creation_event_count += 1;
            if creation_event_count > 1 {
                malformed_creation_evidence = true;
                break;
            }
            let Some(origin_obj) = val.get("origin").and_then(|v| v.as_object()) else {
                malformed_creation_evidence = true;
                break;
            };
            match origin_obj.get("kind").and_then(|v| v.as_str()) {
                Some("user") => {
                    creation_event_origin = Some("user_local");
                }
                Some("delegation") => {
                    let req_non_empty = origin_obj
                        .get("request_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty());
                    let parent_non_empty = origin_obj
                        .get("parent_thread_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty());
                    if req_non_empty || parent_non_empty {
                        creation_event_origin = Some("delegated");
                    } else {
                        // Legacy remote create_thread compatibility path (empty request_id &
                        // empty parent_thread_id): insufficient proof, stays `unknown`.
                        creation_event_origin = None;
                    }
                }
                _ => {
                    creation_event_origin = None;
                }
            }
        }

        if !malformed_creation_evidence
            && creation_event_count == 1
            && let Some(origin_code) = creation_event_origin
        {
            updated += update_stmt.execute(rusqlite::params![origin_code, cand.id])?;
            continue;
        }

        // Priority 4 (explicit manual fork metadata).
        let is_fork = cand
            .forked_from_thread_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || cand
                .fork_mode
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        if is_fork {
            updated += update_stmt.execute(rusqlite::params!["user_fork", cand.id])?;
        }
    }

    Ok(updated)
}

/// Applies Schema v20 cross-harness handoff chain columns, indexes, and `thread_handoffs` table
/// idempotently inside `tx` (`WO-154`).
pub fn apply_migration_020_in_tx(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    if !table_has_column(tx, "threads", "handoff_chain_id")? {
        tx.execute_batch("ALTER TABLE threads ADD COLUMN handoff_chain_id TEXT;")?;
    }
    if !table_has_column(tx, "threads", "is_handoff_head")? {
        tx.execute_batch(
            "ALTER TABLE threads ADD COLUMN is_handoff_head INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_threads_handoff_chain
            ON threads (handoff_chain_id, is_handoff_head, updated_at_ms DESC)
            WHERE handoff_chain_id IS NOT NULL;

        CREATE TABLE IF NOT EXISTS thread_handoffs (
            id                  TEXT PRIMARY KEY,
            chain_id            TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
            ordinal             INTEGER NOT NULL,
            from_thread_id      TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
            from_item_seq       INTEGER NOT NULL,
            to_thread_id        TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
            to_start_item_seq   INTEGER NOT NULL,
            trigger_kind        TEXT NOT NULL,
            handoff_mode        TEXT NOT NULL,
            source_user_item_id TEXT,
            from_cwd            TEXT,
            from_git_branch     TEXT,
            from_git_head_sha   TEXT,
            carried_bytes       INTEGER NOT NULL DEFAULT 0,
            omitted_turns       INTEGER NOT NULL DEFAULT 0,
            drift_summary       TEXT,
            carried_preview     TEXT,
            created_at_ms       INTEGER NOT NULL,
            UNIQUE (chain_id, ordinal)
        );
        CREATE INDEX IF NOT EXISTS idx_thread_handoffs_to
            ON thread_handoffs (to_thread_id, ordinal DESC);
        CREATE INDEX IF NOT EXISTS idx_thread_handoffs_from
            ON thread_handoffs (from_thread_id, ordinal DESC);",
    )?;
    Ok(())
}
