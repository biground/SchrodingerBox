//! Transactional SQLite persistence for `peer_invites`, `peer_grants`, and
//! `peer_grant_workspaces` (`Schema v16`, `WO-119A-1`).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{Context as Sha256Context, SHA256};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::search::escape_like_pattern;
use super::{
    SharedWorkspaceThreadsPage, StoreError, WorkbenchDb, next_unique_id,
    parse_thread_summary_row_strict,
};
use crate::delegation::DelegationPhase;
use crate::model::{HarnessKind, PendingInteractionRef, ThreadCreationOrigin};
use crate::peer::identity::{encode_lower_hex, validate_host_id};
use crate::peer::{
    ListRemoteThreadsResponse, ListThreadIndexParams, ListThreadIndexResponse,
    MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES, PeerCapabilities, PeerGrantDraft, PeerPermissionGrant,
    RemotePendingInteraction, RemoteThreadIndexRow, RemoteThreadRollup, RemoteThreadSummary,
    ThreadIndexView, ThreadOriginGroup, ThreadStatusFilter, constant_time_eq_ascii,
    hash_pairing_secret_hex, normalize_sha256_hex, sha256_hex, validate_grant_draft,
    validate_opaque_remote_id,
};

/// Lifecycle status of a persisted one-time permissioned pairing invite (`peer_invites.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerInviteStatus {
    Active,
    Redeemed,
    Cancelled,
    Expired,
}

impl PeerInviteStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Redeemed => "redeemed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "redeemed" => Ok(Self::Redeemed),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            other => Err(StoreError::InvalidInput(format!(
                "invalid peer_invite status '{other}'"
            ))),
        }
    }
}

/// Persisted row in `peer_invites` (`Schema v16`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInviteRecord {
    pub invite_id: String,
    pub secret_hash: String,
    pub issuer_host_id: String,
    pub issuer_fp: String,
    pub grant_snapshot_json: String,
    pub grant_digest: String,
    pub expires_at_ms: i64,
    pub status: PeerInviteStatus,
    pub redeemed_peer_id: Option<String>,
    pub redeemed_fp: Option<String>,
    pub redeemed_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// Parameters for creating a new persisted one-time permissioned pairing invite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePeerInviteParams {
    pub invite_id: String,
    pub secret_hash: String,
    pub issuer_host_id: String,
    pub issuer_fp: String,
    pub draft: PeerGrantDraft,
    pub grant_digest: String,
    pub expires_at_ms: i64,
}

/// Parameters for atomically redeeming a one-time `wbpair2:` invite into a bound peer grant.
#[derive(Clone, PartialEq, Eq)]
pub struct RedeemPeerInviteParams {
    pub invite_id: String,
    pub secret: String,
    pub grant_digest: String,
    pub peer_host_id: String,
    pub peer_display_name: String,
    pub peer_fp: String,
    pub peer_endpoints: Vec<String>,
    pub peer_relay_url: Option<String>,
}

impl fmt::Debug for RedeemPeerInviteParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedeemPeerInviteParams")
            .field("invite_id", &self.invite_id)
            .field("secret", &"<redacted>")
            .field("grant_digest", &self.grant_digest)
            .field("peer_host_id", &self.peer_host_id)
            .field("peer_display_name", &self.peer_display_name)
            .field("peer_fp", &self.peer_fp)
            .field("peer_endpoints", &self.peer_endpoints)
            .field("peer_relay_url", &self.peer_relay_url)
            .finish()
    }
}

struct ResolvedWorkspaceBinding {
    shared_workspace_id: String,
    project_id: String,
    root_identity: String,
}

/// Computes an opaque OS handle-backed root identity digest for a local project directory (`P0-01`).
/// Never transmitted to remote peers. Returns an empty sentinel when the directory does not exist
/// or cannot be verified, which `authorize_file_bytes_scope` and `read_scoped_file_chunk` fail-closed reject.
fn compute_root_identity(local_path: &str) -> String {
    crate::peer::compute_workspace_root_identity(Path::new(local_path)).unwrap_or_default()
}

fn resolve_enabled_workspace_bindings_in_conn(
    conn: &Connection,
    allowed_workspace_ids: &[String],
) -> Result<Vec<ResolvedWorkspaceBinding>, StoreError> {
    let mut bindings = Vec::with_capacity(allowed_workspace_ids.len());
    for sw_id in allowed_workspace_ids {
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT sw.shared_workspace_id, p.id, p.path
                 FROM shared_workspaces sw
                 INNER JOIN projects p ON p.id = sw.project_id
                 WHERE sw.shared_workspace_id = ?1 AND sw.enabled = 1",
                params![sw_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((shared_workspace_id, project_id, local_path)) = row else {
            return Err(StoreError::InvalidInput(format!(
                "workspace_not_shared: shared_workspace_id '{sw_id}' is not enabled"
            )));
        };
        bindings.push(ResolvedWorkspaceBinding {
            shared_workspace_id,
            project_id,
            root_identity: compute_root_identity(&local_path),
        });
    }
    Ok(bindings)
}

fn load_grant_workspaces_in_conn(
    conn: &Connection,
    grant_id: &str,
) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT pgw.shared_workspace_id
         FROM peer_grant_workspaces pgw
         INNER JOIN shared_workspaces sw
             ON sw.shared_workspace_id = pgw.shared_workspace_id
            AND sw.project_id = pgw.project_id
            AND sw.enabled = 1
         WHERE pgw.grant_id = ?1
         ORDER BY pgw.shared_workspace_id ASC",
    )?;
    let rows = stmt.query_map(params![grant_id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn decode_peer_grant_row(
    conn: &Connection,
    row: (
        String,
        String,
        String,
        i64,
        Option<String>,
        String,
        String,
        String,
        Option<i64>,
        Option<i64>,
        i64,
    ),
) -> Result<PeerPermissionGrant, StoreError> {
    let (
        peer_id,
        grant_id,
        bound_fp,
        version,
        source_invite_id,
        capabilities_json,
        allowed_harnesses_json,
        allowed_models_json,
        expires_at_ms,
        revoked_at_ms,
        updated_at_ms,
    ) = row;
    let capabilities: PeerCapabilities = serde_json::from_str(&capabilities_json)?;
    let allowed_harnesses: Vec<HarnessKind> = serde_json::from_str(&allowed_harnesses_json)?;
    let allowed_models: BTreeMap<HarnessKind, Vec<String>> =
        serde_json::from_str(&allowed_models_json)?;
    let allowed_workspace_ids = load_grant_workspaces_in_conn(conn, &grant_id)?;

    Ok(PeerPermissionGrant {
        peer_id,
        grant_id,
        bound_fp,
        version,
        source_invite_id,
        allowed_workspace_ids,
        allowed_harnesses,
        allowed_models,
        capabilities,
        expires_at_ms,
        revoked_at_ms,
        updated_at_ms,
    })
}

fn get_peer_grant_in_conn(
    conn: &Connection,
    peer_id: &str,
) -> Result<Option<PeerPermissionGrant>, StoreError> {
    let row = conn
        .query_row(
            "SELECT peer_id, grant_id, bound_fp, version, source_invite_id,
                    capabilities_json, allowed_harnesses_json, allowed_models_json,
                    expires_at_ms, revoked_at_ms, updated_at_ms
             FROM peer_grants
             WHERE peer_id = ?1",
            params![peer_id.trim()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, i64>(10)?,
                ))
            },
        )
        .optional()?;
    row.map(|r| decode_peer_grant_row(conn, r)).transpose()
}

fn replace_grant_workspaces_in_conn(
    conn: &Connection,
    grant_id: &str,
    bindings: &[ResolvedWorkspaceBinding],
) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM peer_grant_workspaces WHERE grant_id = ?1",
        params![grant_id],
    )?;
    for b in bindings {
        conn.execute(
            "INSERT INTO peer_grant_workspaces (
                grant_id, shared_workspace_id, project_id, root_identity, root_version
             ) VALUES (?1, ?2, ?3, ?4, 1)",
            params![grant_id, b.shared_workspace_id, b.project_id, b.root_identity],
        )?;
    }
    Ok(())
}

/// Invalidates all `peer_grant_workspaces` bindings referencing `shared_workspace_id` and bumps
/// the `version` of every affected `peer_grants` row.
pub(super) fn invalidate_peer_grant_workspaces_for_shared_id_in_conn(
    conn: &Connection,
    shared_workspace_id: &str,
    now_ms: i64,
) -> Result<usize, StoreError> {
    let sw_id = shared_workspace_id.trim();
    if sw_id.is_empty() {
        return Ok(0);
    }
    let grant_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT grant_id FROM peer_grant_workspaces WHERE shared_workspace_id = ?1",
        )?;
        let rows = stmt.query_map(params![sw_id], |r| r.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for r in rows {
            ids.push(r?);
        }
        ids
    };
    let deleted = conn.execute(
        "DELETE FROM peer_grant_workspaces WHERE shared_workspace_id = ?1",
        params![sw_id],
    )?;
    for grant_id in grant_ids {
        conn.execute(
            "UPDATE peer_grants
             SET version = version + 1, updated_at_ms = ?1
             WHERE grant_id = ?2",
            params![now_ms, grant_id],
        )?;
    }
    Ok(deleted)
}

/// Invalidates all `peer_grant_workspaces` bindings referencing `project_id` and bumps
/// the `version` of every affected `peer_grants` row.
pub(super) fn invalidate_peer_grant_workspaces_for_project_in_conn(
    conn: &Connection,
    project_id: &str,
    now_ms: i64,
) -> Result<usize, StoreError> {
    let pid = project_id.trim();
    if pid.is_empty() {
        return Ok(0);
    }
    let grant_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT grant_id FROM peer_grant_workspaces WHERE project_id = ?1",
        )?;
        let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for r in rows {
            ids.push(r?);
        }
        ids
    };
    let deleted = conn.execute(
        "DELETE FROM peer_grant_workspaces WHERE project_id = ?1",
        params![pid],
    )?;
    for grant_id in grant_ids {
        conn.execute(
            "UPDATE peer_grants
             SET version = version + 1, updated_at_ms = ?1
             WHERE grant_id = ?2",
            params![now_ms, grant_id],
        )?;
    }
    Ok(deleted)
}

impl WorkbenchDb {
    /// Persists a newly issued one-time permissioned pairing invite (`Schema v16`).
    pub fn create_peer_invite(
        &mut self,
        req: &CreatePeerInviteParams,
        now_ms: i64,
    ) -> Result<PeerInviteRecord, StoreError> {
        let invite_id = validate_opaque_remote_id("invite_id", &req.invite_id)
            .map_err(|rej| StoreError::InvalidInput(rej.reason))?;
        let secret_hash = normalize_sha256_hex(&req.secret_hash)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let issuer_host_id =
            validate_host_id(&req.issuer_host_id).map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let issuer_fp = normalize_sha256_hex(&req.issuer_fp)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let draft = validate_grant_draft(&req.draft)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let expected_digest = draft.digest_hex();
        let supplied_digest = normalize_sha256_hex(&req.grant_digest)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        if !constant_time_eq_ascii(&expected_digest, &supplied_digest) {
            return Err(StoreError::InvalidInput(
                "grant_digest_mismatch: supplied grant_digest does not match draft".into(),
            ));
        }
        if req.expires_at_ms <= now_ms {
            return Err(StoreError::InvalidInput(
                "invite_expired: expires_at_ms must be in the future".into(),
            ));
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = resolve_enabled_workspace_bindings_in_conn(&tx, &draft.allowed_workspace_ids)?;
        let grant_snapshot_json = serde_json::to_string(&draft)?;
        tx.execute(
            "INSERT INTO peer_invites (
                invite_id, secret_hash, issuer_host_id, issuer_fp,
                grant_snapshot_json, grant_digest, expires_at_ms, status,
                redeemed_peer_id, redeemed_fp, redeemed_at_ms, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', NULL, NULL, NULL, ?8)",
            params![
                invite_id,
                secret_hash,
                issuer_host_id,
                issuer_fp,
                grant_snapshot_json,
                expected_digest,
                req.expires_at_ms,
                now_ms
            ],
        )?;
        tx.commit()?;

        self.get_peer_invite(&invite_id)?
            .ok_or_else(|| StoreError::NotFound(format!("peer invite '{invite_id}'")))
    }

    /// Reads one persisted invite by `invite_id`.
    pub fn get_peer_invite(&self, invite_id: &str) -> Result<Option<PeerInviteRecord>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT invite_id, secret_hash, issuer_host_id, issuer_fp,
                        grant_snapshot_json, grant_digest, expires_at_ms, status,
                        redeemed_peer_id, redeemed_fp, redeemed_at_ms, created_at_ms
                 FROM peer_invites
                 WHERE invite_id = ?1",
                params![invite_id.trim()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, Option<i64>>(10)?,
                        row.get::<_, i64>(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            invite_id,
            secret_hash,
            issuer_host_id,
            issuer_fp,
            grant_snapshot_json,
            grant_digest,
            expires_at_ms,
            status_raw,
            redeemed_peer_id,
            redeemed_fp,
            redeemed_at_ms,
            created_at_ms,
        )) = row
        else {
            return Ok(None);
        };
        Ok(Some(PeerInviteRecord {
            invite_id,
            secret_hash,
            issuer_host_id,
            issuer_fp,
            grant_snapshot_json,
            grant_digest,
            expires_at_ms,
            status: PeerInviteStatus::parse(&status_raw)?,
            redeemed_peer_id,
            redeemed_fp,
            redeemed_at_ms,
            created_at_ms,
        }))
    }

    /// Cancels an active one-time invite (`active -> cancelled`). Returns `true` if a row was
    /// cancelled, `false` if unknown or already redeemed/cancelled/expired.
    pub fn cancel_peer_invite(&mut self, invite_id: &str, _now_ms: i64) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE peer_invites
             SET status = 'cancelled'
             WHERE invite_id = ?1 AND status = 'active'",
            params![invite_id.trim()],
        )?;
        Ok(changed > 0)
    }

    /// Returns `true` iff at least one unconsumed, unexpired (`status = 'active'` and
    /// `expires_at_ms > now_ms`) permissioned pairing invite exists in `peer_invites` (`WO-130`).
    pub fn has_active_peer_invite(&self, now_ms: i64) -> Result<bool, StoreError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM peer_invites
                 WHERE status = 'active' AND expires_at_ms > ?1
                 LIMIT 1",
                params![now_ms],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    /// Atomically verifies and redeems a one-time `wbpair2:` invite inside a single write
    /// transaction:
    /// - Validates `status = 'active'`, `now_ms < expires_at_ms`, `secret_hash`, and `grant_digest`.
    /// - Performs conditional `UPDATE peer_invites SET status='redeemed' WHERE status='active'`
    ///   requiring exactly 1 row modified (prevents double-spend / concurrent race).
    /// - Refuses self-redemption, refuses overwriting an existing peer's pinned fingerprint, and
    ///   refuses reviving a revoked peer.
    /// - Binds `paired_peers` + writes `peer_grants` + `peer_grant_workspaces` atomically.
    pub fn redeem_peer_invite_tx(
        &mut self,
        req: &RedeemPeerInviteParams,
        now_ms: i64,
    ) -> Result<PeerPermissionGrant, StoreError> {
        let invite_id = validate_opaque_remote_id("invite_id", &req.invite_id)
            .map_err(|rej| StoreError::InvalidInput(rej.reason))?;
        let peer_host_id = validate_host_id(&req.peer_host_id)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let peer_fp = normalize_sha256_hex(&req.peer_fp)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let supplied_digest = normalize_sha256_hex(&req.grant_digest)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        let peer_display_name = req.peer_display_name.trim().to_string();
        if peer_display_name.is_empty() {
            return Err(StoreError::InvalidInput(
                "peer_display_name must not be empty".into(),
            ));
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let invite_row = tx
            .query_row(
                "SELECT secret_hash, issuer_host_id, issuer_fp, grant_snapshot_json,
                        grant_digest, expires_at_ms, status
                 FROM peer_invites
                 WHERE invite_id = ?1",
                params![invite_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            secret_hash,
            issuer_host_id,
            issuer_fp,
            grant_snapshot_json,
            grant_digest,
            expires_at_ms,
            status_raw,
        )) = invite_row
        else {
            return Err(StoreError::NotFound(format!(
                "invite_not_found: peer invite '{invite_id}' not found"
            )));
        };

        let status = PeerInviteStatus::parse(&status_raw)?;
        match status {
            PeerInviteStatus::Active => {}
            PeerInviteStatus::Redeemed => {
                return Err(StoreError::InvalidInput(
                    "invite_already_redeemed: pairing invite has already been redeemed".into(),
                ));
            }
            PeerInviteStatus::Cancelled => {
                return Err(StoreError::InvalidInput(
                    "invite_cancelled: pairing invite has been cancelled".into(),
                ));
            }
            PeerInviteStatus::Expired => {
                return Err(StoreError::InvalidInput(
                    "invite_expired: pairing invite has expired".into(),
                ));
            }
        }

        if now_ms >= expires_at_ms {
            return Err(StoreError::InvalidInput(
                "invite_expired: pairing invite has expired".into(),
            ));
        }

        let actual_secret_hash = hash_pairing_secret_hex(&req.secret);
        if !constant_time_eq_ascii(&secret_hash, &actual_secret_hash) {
            return Err(StoreError::InvalidInput(
                "invite_secret_mismatch: invalid pairing invite secret".into(),
            ));
        }

        if !constant_time_eq_ascii(&grant_digest, &supplied_digest) {
            return Err(StoreError::InvalidInput(
                "grant_digest_mismatch: invite grant_digest mismatch".into(),
            ));
        }

        if peer_host_id == issuer_host_id || constant_time_eq_ascii(&peer_fp, &issuer_fp) {
            return Err(StoreError::InvalidInput(
                "self_pairing_forbidden: issuer cannot redeem its own invite".into(),
            ));
        }

        let draft: PeerGrantDraft = serde_json::from_str(&grant_snapshot_json)?;
        let validated_draft = validate_grant_draft(&draft)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        if !constant_time_eq_ascii(&validated_draft.digest_hex(), &grant_digest) {
            return Err(StoreError::InvalidInput(
                "grant_digest_mismatch: stored invite snapshot does not match grant_digest".into(),
            ));
        }

        // Strict identity binding checks: never overwrite a different fingerprint and never
        // revive a revoked peer.
        let existing_by_id: Option<(String, i64)> = tx
            .query_row(
                "SELECT cert_sha256, revoked FROM paired_peers WHERE host_id = ?1",
                params![peer_host_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((existing_fp, revoked)) = existing_by_id.as_ref() {
            if *revoked != 0 {
                return Err(StoreError::InvalidInput(format!(
                    "peer_revoked: cannot revive revoked peer '{peer_host_id}'"
                )));
            }
            if !constant_time_eq_ascii(existing_fp, &peer_fp) {
                return Err(StoreError::InvalidInput(format!(
                    "peer_fingerprint_mismatch: peer '{peer_host_id}' is already bound to a different certificate fingerprint"
                )));
            }
        }

        let existing_by_fp: Option<String> = tx
            .query_row(
                "SELECT host_id FROM paired_peers WHERE cert_sha256 = ?1",
                params![peer_fp],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(bound_host_id) = existing_by_fp
            && bound_host_id != peer_host_id
        {
            return Err(StoreError::InvalidInput(format!(
                "peer_fingerprint_conflict: certificate fingerprint is already bound to host '{bound_host_id}'"
            )));
        }

        let workspace_bindings =
            resolve_enabled_workspace_bindings_in_conn(&tx, &validated_draft.allowed_workspace_ids)?;

        // Atomic single-use transition: MUST match exactly 1 active row.
        let redeemed_rows = tx.execute(
            "UPDATE peer_invites
             SET status = 'redeemed',
                 redeemed_peer_id = ?1,
                 redeemed_fp = ?2,
                 redeemed_at_ms = ?3
             WHERE invite_id = ?4 AND status = 'active'",
            params![peer_host_id, peer_fp, now_ms, invite_id],
        )?;
        if redeemed_rows != 1 {
            return Err(StoreError::InvalidInput(
                "invite_already_redeemed: pairing invite was already consumed".into(),
            ));
        }

        let endpoints_json = serde_json::to_string(&req.peer_endpoints)?;
        let relay_url = req
            .peer_relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if existing_by_id.is_some() {
            tx.execute(
                "UPDATE paired_peers
                 SET display_name = ?1,
                     endpoints_json = ?2,
                     relay_url = ?3,
                     updated_at_ms = ?4
                 WHERE host_id = ?5 AND cert_sha256 = ?6 AND revoked = 0",
                params![
                    peer_display_name,
                    endpoints_json,
                    relay_url,
                    now_ms,
                    peer_host_id,
                    peer_fp
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO paired_peers (
                    host_id, display_name, cert_sha256, endpoints_json, relay_url,
                    paired_at_ms, revoked, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?6)",
                params![
                    peer_host_id,
                    peer_display_name,
                    peer_fp,
                    endpoints_json,
                    relay_url,
                    now_ms
                ],
            )?;
        }

        let capabilities_json = serde_json::to_string(&validated_draft.capabilities)?;
        let allowed_harnesses_json = serde_json::to_string(&validated_draft.allowed_harnesses)?;
        let allowed_models_json = serde_json::to_string(&validated_draft.allowed_models)?;

        let existing_grant: Option<(String, String)> = tx
            .query_row(
                "SELECT grant_id, bound_fp FROM peer_grants WHERE peer_id = ?1",
                params![peer_host_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let grant_id = if let Some((existing_grant_id, existing_bound_fp)) = existing_grant {
            if !constant_time_eq_ascii(&existing_bound_fp, &peer_fp) {
                return Err(StoreError::InvalidInput(format!(
                    "peer_fingerprint_mismatch: existing grant for '{peer_host_id}' has a different bound fingerprint"
                )));
            }
            tx.execute(
                "UPDATE peer_grants
                 SET version = version + 1,
                     source_invite_id = ?1,
                     capabilities_json = ?2,
                     allowed_harnesses_json = ?3,
                     allowed_models_json = ?4,
                     expires_at_ms = ?5,
                     revoked_at_ms = NULL,
                     updated_at_ms = ?6
                 WHERE peer_id = ?7",
                params![
                    invite_id,
                    capabilities_json,
                    allowed_harnesses_json,
                    allowed_models_json,
                    validated_draft.expires_at_ms,
                    now_ms,
                    peer_host_id
                ],
            )?;
            existing_grant_id
        } else {
            let new_grant_id = next_unique_id("pgr", now_ms);
            tx.execute(
                "INSERT INTO peer_grants (
                    peer_id, grant_id, bound_fp, version, source_invite_id,
                    capabilities_json, allowed_harnesses_json, allowed_models_json,
                    expires_at_ms, revoked_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
                params![
                    peer_host_id,
                    new_grant_id,
                    peer_fp,
                    invite_id,
                    capabilities_json,
                    allowed_harnesses_json,
                    allowed_models_json,
                    validated_draft.expires_at_ms,
                    now_ms
                ],
            )?;
            new_grant_id
        };

        replace_grant_workspaces_in_conn(&tx, &grant_id, &workspace_bindings)?;
        let grant = get_peer_grant_in_conn(&tx, &peer_host_id)?
            .ok_or_else(|| StoreError::NotFound(format!("peer grant for '{peer_host_id}'")))?;
        tx.commit()?;
        Ok(grant)
    }

    /// Reads the merged [`PeerPermissionGrant`] projection for `peer_id` (if any).
    pub fn get_peer_grant(&self, peer_id: &str) -> Result<Option<PeerPermissionGrant>, StoreError> {
        get_peer_grant_in_conn(&self.conn, peer_id)
    }

    /// Lists all persisted [`PeerPermissionGrant`] projections ordered by `updated_at_ms DESC`.
    pub fn list_peer_grants(&self) -> Result<Vec<PeerPermissionGrant>, StoreError> {
        let rows = {
            let mut stmt = self.conn.prepare(
                "SELECT peer_id, grant_id, bound_fp, version, source_invite_id,
                        capabilities_json, allowed_harnesses_json, allowed_models_json,
                        expires_at_ms, revoked_at_ms, updated_at_ms
                 FROM peer_grants
                 ORDER BY updated_at_ms DESC, peer_id ASC",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, i64>(10)?,
                ))
            })?;
            let mut list = Vec::new();
            for r in mapped {
                list.push(r?);
            }
            list
        };
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(decode_peer_grant_row(&self.conn, row)?);
        }
        Ok(out)
    }

    /// Creates (when `expected_version == 0` and no row exists) or optimistically updates
    /// (`expected_version == current_version`) a peer's permission grant, incrementing `version`.
    pub fn upsert_peer_grant_with_version(
        &mut self,
        peer_id: &str,
        expected_version: i64,
        draft: &PeerGrantDraft,
        now_ms: i64,
    ) -> Result<PeerPermissionGrant, StoreError> {
        let peer_id = peer_id.trim();
        if peer_id.is_empty() {
            return Err(StoreError::InvalidInput("peer_id must not be empty".into()));
        }
        if expected_version < 0 {
            return Err(StoreError::InvalidInput(
                "version_conflict: expected_version must be non-negative".into(),
            ));
        }
        let validated_draft = validate_grant_draft(draft)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let peer_row: Option<(String, i64)> = tx
            .query_row(
                "SELECT cert_sha256, revoked FROM paired_peers WHERE host_id = ?1",
                params![peer_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((peer_fp, revoked)) = peer_row else {
            return Err(StoreError::NotFound(format!(
                "paired peer '{peer_id}' not found"
            )));
        };
        if revoked != 0 {
            return Err(StoreError::InvalidInput(format!(
                "peer_revoked: cannot grant permissions to revoked peer '{peer_id}'"
            )));
        }

        let workspace_bindings =
            resolve_enabled_workspace_bindings_in_conn(&tx, &validated_draft.allowed_workspace_ids)?;

        let capabilities_json = serde_json::to_string(&validated_draft.capabilities)?;
        let allowed_harnesses_json = serde_json::to_string(&validated_draft.allowed_harnesses)?;
        let allowed_models_json = serde_json::to_string(&validated_draft.allowed_models)?;

        let existing: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT grant_id, bound_fp, version FROM peer_grants WHERE peer_id = ?1",
                params![peer_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let grant_id = match existing {
            None => {
                if expected_version != 0 {
                    return Err(StoreError::InvalidInput(format!(
                        "version_conflict: grant for '{peer_id}' does not exist (expected version {expected_version}, actual 0)"
                    )));
                }
                let new_grant_id = next_unique_id("pgr", now_ms);
                tx.execute(
                    "INSERT INTO peer_grants (
                        peer_id, grant_id, bound_fp, version, source_invite_id,
                        capabilities_json, allowed_harnesses_json, allowed_models_json,
                        expires_at_ms, revoked_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, 1, NULL, ?4, ?5, ?6, ?7, NULL, ?8)",
                    params![
                        peer_id,
                        new_grant_id,
                        peer_fp,
                        capabilities_json,
                        allowed_harnesses_json,
                        allowed_models_json,
                        validated_draft.expires_at_ms,
                        now_ms
                    ],
                )?;
                new_grant_id
            }
            Some((existing_grant_id, bound_fp, current_version)) => {
                if !constant_time_eq_ascii(&bound_fp, &peer_fp) {
                    return Err(StoreError::InvalidInput(format!(
                        "peer_fingerprint_mismatch: grant bound_fp does not match paired peer '{peer_id}'"
                    )));
                }
                if current_version != expected_version {
                    return Err(StoreError::InvalidInput(format!(
                        "version_conflict: expected version {expected_version}, actual version {current_version}"
                    )));
                }
                let updated = tx.execute(
                    "UPDATE peer_grants
                     SET version = version + 1,
                         capabilities_json = ?1,
                         allowed_harnesses_json = ?2,
                         allowed_models_json = ?3,
                         expires_at_ms = ?4,
                         revoked_at_ms = NULL,
                         updated_at_ms = ?5
                     WHERE peer_id = ?6 AND version = ?7",
                    params![
                        capabilities_json,
                        allowed_harnesses_json,
                        allowed_models_json,
                        validated_draft.expires_at_ms,
                        now_ms,
                        peer_id,
                        expected_version
                    ],
                )?;
                if updated != 1 {
                    return Err(StoreError::InvalidInput(format!(
                        "version_conflict: concurrent update detected for '{peer_id}'"
                    )));
                }
                existing_grant_id
            }
        };

        replace_grant_workspaces_in_conn(&tx, &grant_id, &workspace_bindings)?;
        let grant = get_peer_grant_in_conn(&tx, peer_id)?
            .ok_or_else(|| StoreError::NotFound(format!("peer grant for '{peer_id}'")))?;
        tx.commit()?;
        Ok(grant)
    }

    /// Revokes a peer's inbound permission grant immediately (`revoked_at_ms = now_ms`,
    /// bumping `version`). Does not delete `paired_peers` so outbound trust/reverse direction stays intact.
    pub fn revoke_peer_grant(&mut self, peer_id: &str, now_ms: i64) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE peer_grants
             SET revoked_at_ms = ?1,
                 version = version + 1,
                 updated_at_ms = ?1
             WHERE peer_id = ?2",
            params![now_ms, peer_id.trim()],
        )?;
        Ok(changed > 0)
    }

    /// Paginates thread summaries strictly scoped to workspaces, harnesses, and models permitted
    /// by `grant`. Authorization filtering executes BEFORE `limit`, `has_more`, and `next_cursor`
    /// computation so unauthorized threads never leak via counts or pagination cursors.
    pub fn list_granted_shared_workspace_threads(
        &self,
        grant: &PeerPermissionGrant,
        shared_workspace_id: Option<&str>,
        search: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
        now_ms: i64,
    ) -> Result<SharedWorkspaceThreadsPage, StoreError> {
        let limit = limit.clamp(1, 100);
        let allowed_ws: BTreeSet<&str> = grant
            .allowed_workspace_ids
            .iter()
            .map(String::as_str)
            .collect();
        if allowed_ws.is_empty() || grant.allowed_harnesses.is_empty() {
            return Ok(SharedWorkspaceThreadsPage {
                threads: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        let sw_filter = shared_workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(sw) = sw_filter
            && !allowed_ws.contains(sw)
        {
            return Ok(SharedWorkspaceThreadsPage {
                threads: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        let search_trimmed = search.map(str::trim).filter(|s| !s.is_empty());
        let like_pattern = search_trimmed.map(|q| format!("%{}%", escape_like_pattern(q)));

        let parsed_cursor: Option<(i64, String)> = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => {
                let Some((ts_str, id_str)) = raw.split_once(':') else {
                    return Err(StoreError::InvalidInput(format!(
                        "invalid thread pagination cursor '{raw}'"
                    )));
                };
                let ts = ts_str.parse::<i64>().map_err(|_| {
                    StoreError::InvalidInput(format!("invalid cursor timestamp in '{raw}'"))
                })?;
                if id_str.is_empty() {
                    return Err(StoreError::InvalidInput(format!(
                        "invalid cursor thread id in '{raw}'"
                    )));
                }
                Some((ts, id_str.to_string()))
            }
        };

        let cursor_ts = parsed_cursor.as_ref().map(|(ts, _)| *ts);
        let cursor_id = parsed_cursor.as_ref().map(|(_, id)| id.as_str());

        let mut stmt = self.conn.prepare(
            "SELECT
                t.id, t.project_id, t.title, t.harness, t.native_session_id,
                t.model_id, t.thinking_level, t.status_kind, t.status_summary,
                t.pending_interactions_json, t.elapsed_secs,
                t.context_used_tokens, t.context_window_tokens, t.updated_at_ms,
                (SELECT COUNT(*) FROM transcript_items ti WHERE ti.thread_id = t.id),
                t.has_unread_changes,
                t.parent_thread_id,
                t.delegation_request_id,
                (SELECT dr.phase
                 FROM delegation_requests dr
                 WHERE dr.target_host_id IS NULL
                   AND (
                       (t.delegation_request_id IS NOT NULL
                        AND (dr.id = t.delegation_request_id OR dr.request_id = t.delegation_request_id)
                        AND (dr.child_thread_id IS NULL OR dr.child_thread_id = t.id))
                       OR dr.child_thread_id = t.id
                   )
                 ORDER BY dr.updated_at_ms DESC
                 LIMIT 1),
                t.permission_mode,
                sw.shared_workspace_id
             FROM threads t
             INNER JOIN shared_workspaces sw ON sw.project_id = t.project_id AND sw.enabled = 1
             INNER JOIN peer_grant_workspaces pgw
                 ON pgw.grant_id = ?1
                AND pgw.shared_workspace_id = sw.shared_workspace_id
                AND pgw.project_id = sw.project_id
             WHERE t.archived_at_ms IS NULL
               AND t.is_handoff_head = 1
               AND (?2 IS NULL OR sw.shared_workspace_id = ?2)
               AND (?3 IS NULL OR t.title LIKE ?3 ESCAPE '\\' COLLATE NOCASE)
               AND (?4 IS NULL OR (t.updated_at_ms < ?4 OR (t.updated_at_ms = ?4 AND t.id > ?5)))
             ORDER BY t.updated_at_ms DESC, t.id ASC",
        )?;

        let rows = stmt.query_map(
            params![&grant.grant_id, sw_filter, like_pattern, cursor_ts, cursor_id],
            |row| {
                let summary_opt = parse_thread_summary_row_strict(row, now_ms)?;
                let shared_ws_id: String = row.get(20)?;
                Ok(summary_opt.map(|summary| (shared_ws_id, summary)))
            },
        )?;

        let mut items = Vec::with_capacity(limit);
        let mut has_more = false;
        for row in rows {
            let Some((sw_id, summary)) = row? else {
                continue;
            };
            if !grant.allows_workspace(&sw_id)
                || !grant.allows_harness_and_model(summary.harness, summary.model_id.as_deref())
            {
                continue;
            }
            let chain_harnesses = self.list_chain_harnesses_up_to(&summary.id)?;
            if chain_harnesses
                .iter()
                .any(|&h| !grant.allowed_harnesses.contains(&h))
            {
                continue;
            }
            if items.len() >= limit {
                has_more = true;
                break;
            }
            items.push((sw_id, summary));
        }

        let next_cursor = if has_more {
            items
                .last()
                .map(|(_, s)| format!("{}:{}", s.updated_at_ms, s.id))
        } else {
            None
        };

        Ok(SharedWorkspaceThreadsPage {
            threads: items,
            next_cursor,
            has_more,
        })
    }

    /// Reads `(project_id, root_identity)` persisted on `peer_grant_workspaces` for an active
    /// grant + enabled shared workspace binding (`WO-142A`, Section 5.3).
    pub fn get_peer_grant_workspace_binding(
        &self,
        grant_id: &str,
        shared_workspace_id: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        self.conn
            .query_row(
                "SELECT pgw.project_id, pgw.root_identity
                 FROM peer_grant_workspaces pgw
                 INNER JOIN shared_workspaces sw
                     ON sw.shared_workspace_id = pgw.shared_workspace_id
                    AND sw.project_id = pgw.project_id
                    AND sw.enabled = 1
                 WHERE pgw.grant_id = ?1
                   AND pgw.shared_workspace_id = ?2",
                params![grant_id.trim(), shared_workspace_id.trim()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Returns all currently visible non-archived thread IDs and a deterministic SHA-256 summary
    /// digest computed strictly over the **grant-sanitized** visible index projection (`P1-01a`, `P1-03`).
    ///
    /// Never hashes hidden `parent_thread_id` or unverified/non-local `delegation_request_id`
    /// values, so mutating or deleting an unauthorized parent without changing the caller's
    /// visible index produces an identical digest and leaks zero invalidation pushes.
    pub fn compute_granted_thread_index_snapshot(
        &self,
        grant: &PeerPermissionGrant,
    ) -> Result<(Vec<String>, String), StoreError> {
        let mut hasher = Sha256Context::new(&SHA256);
        hasher.update(b"sb-thread-index-digest-v2\0");
        let graph = self.build_authorized_thread_graph(grant, None)?;
        if graph.nodes.is_empty() {
            return Ok((Vec::new(), encode_lower_hex(hasher.finish().as_ref())));
        }

        let mut order: Vec<usize> = (0..graph.nodes.len()).collect();
        order.sort_by(|&a, &b| graph.nodes[a].id.cmp(&graph.nodes[b].id));

        let mut out = Vec::with_capacity(order.len());
        for idx in order {
            let node = &graph.nodes[idx];
            let visible_parent_id = graph.visible_parent[idx]
                .map(|p_idx| graph.nodes[p_idx].id.as_str())
                .unwrap_or("");
            let verified_del_id = node.verified_delegation_id.as_deref().unwrap_or("");
            let verified_del_phase = node
                .verified_delegation_phase
                .map(|p| p.code())
                .unwrap_or("");
            let rollup = graph.rollup_for(idx);
            let auto_runs = graph.automation_run_count_for(idx);
            let pending_json = serde_json::to_string(&node.pending_refs).unwrap_or_default();
            let category_code = match node.category {
                ThreadNodeCategory::Main => "main",
                ThreadNodeCategory::Delegated => "delegated",
                ThreadNodeCategory::Automation => "automation",
                ThreadNodeCategory::Unclassified => "unclassified",
            };
            let record = format!(
                "{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}:{}:{}:{}:{}\x1f{}\x1e",
                node.id,
                node.shared_workspace_id,
                node.harness.code(),
                node.model_id.as_deref().unwrap_or(""),
                node.title,
                node.status_kind,
                node.pending_refs.len(),
                pending_json,
                node.updated_at_ms,
                visible_parent_id,
                verified_del_id,
                verified_del_phase,
                node.creation_origin.as_str(),
                node.is_delegated,
                category_code,
                rollup.direct_child_count,
                rollup.child_count,
                rollup.running_child_count,
                rollup.attention_child_count,
                auto_runs,
                node.clean_automation_id.as_deref().unwrap_or(""),
            );
            hasher.update(&(record.len() as u64).to_le_bytes());
            hasher.update(record.as_bytes());
            out.push(node.id.clone());
        }
        Ok((out, encode_lower_hex(hasher.finish().as_ref())))
    }

    /// Projects a local [`crate::model::ThreadSummary`] into a grant-sanitized
    /// [`RemoteThreadSummary`] (`P1-02`, `P1-03`):
    /// - Strips `parent_thread_id` whenever the parent is missing, archived, uses an unknown
    ///   harness, or is outside `grant` scope.
    /// - Exposes `delegation_request_id` / `delegation_phase` ONLY when backed by a verified
    ///   local-target (`target_host_id IS NULL`) delegation row permitted under `grant`.
    pub fn build_safe_remote_thread_summary(
        &self,
        host_id: &str,
        grant: &PeerPermissionGrant,
        shared_workspace_id: &str,
        meta: &crate::model::ThreadSummary,
    ) -> Result<RemoteThreadSummary, StoreError> {
        let mut summary = RemoteThreadSummary::from_local_summary(host_id, shared_workspace_id, meta);

        // 1. Strip `parent_thread_id` unless the parent is also visible under `grant`.
        let clean_parent = meta
            .parent_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != meta.id);
        summary.parent_thread_id = if let Some(pid) = clean_parent {
            let parent_row: Option<(String, String, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT sw.shared_workspace_id, t.harness, t.model_id
                     FROM threads t
                     INNER JOIN shared_workspaces sw ON sw.project_id = t.project_id AND sw.enabled = 1
                     INNER JOIN peer_grant_workspaces pgw
                         ON pgw.grant_id = ?1
                        AND pgw.shared_workspace_id = sw.shared_workspace_id
                        AND pgw.project_id = sw.project_id
                     WHERE t.id = ?2
                       AND t.archived_at_ms IS NULL",
                    params![&grant.grant_id, pid],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            match parent_row {
                Some((parent_sw, parent_harness_code, parent_model)) => {
                    match HarnessKind::from_code(&parent_harness_code) {
                        Some(parent_harness)
                            if grant.allows_workspace(&parent_sw)
                                && grant.allows_harness_and_model(
                                    parent_harness,
                                    parent_model.as_deref(),
                                ) =>
                        {
                            Some(pid.to_string())
                        }
                        _ => None,
                    }
                }
                None => None,
            }
        } else {
            None
        };

        // 2. Project ONLY verified local-target delegation metadata permitted under `grant`.
        let clean_del = meta
            .delegation_request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let dr_row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT dr.id, dr.phase, dr.harness
                 FROM delegation_requests dr
                 WHERE dr.target_host_id IS NULL
                   AND dr.child_thread_id = ?1
                   AND dr.workspace_id = ?2
                   AND (?3 IS NULL OR dr.id = ?3 OR dr.request_id = ?3)
                 ORDER BY dr.updated_at_ms DESC
                 LIMIT 1",
                params![&meta.id, &meta.workspace_id, clean_del],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((dr_id, dr_phase_code, dr_harness_code)) = dr_row
            && HarnessKind::from_code(&dr_harness_code)
                .is_some_and(|h| grant.allowed_harnesses.contains(&h))
        {
            let trimmed_id = dr_id.trim();
            summary.delegation_request_id =
                (!trimmed_id.is_empty()).then(|| trimmed_id.to_string());
            summary.delegation_phase = DelegationPhase::from_code(&dr_phase_code);
        } else {
            summary.delegation_request_id = None;
            summary.delegation_phase = None;
        }

        Ok(summary)
    }

    /// Returns all currently visible non-archived thread IDs under `grant` (`WO-142A`, `P1-03`).
    pub fn list_granted_visible_thread_ids(
        &self,
        grant: &PeerPermissionGrant,
    ) -> Result<Vec<String>, StoreError> {
        let (ids, _) = self.compute_granted_thread_index_snapshot(grant)?;
        Ok(ids)
    }

    /// Re-verifies visibility of a bounded batch of candidate thread IDs under `grant` (`WO-142A`, `P1-03`).
    pub fn filter_granted_visible_thread_ids(
        &self,
        grant: &PeerPermissionGrant,
        candidate_ids: &[String],
    ) -> Result<Vec<String>, StoreError> {
        if candidate_ids.is_empty()
            || grant.allowed_workspace_ids.is_empty()
            || grant.allowed_harnesses.is_empty()
        {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT sw.shared_workspace_id, t.harness, t.model_id
             FROM threads t
             INNER JOIN shared_workspaces sw ON sw.project_id = t.project_id AND sw.enabled = 1
             INNER JOIN peer_grant_workspaces pgw
                 ON pgw.grant_id = ?1
                AND pgw.shared_workspace_id = sw.shared_workspace_id
                AND pgw.project_id = sw.project_id
             WHERE t.id = ?2
               AND t.archived_at_ms IS NULL
               AND t.is_handoff_head = 1",
        )?;
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for raw_id in candidate_ids {
            let id = raw_id.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            let row: Option<(String, String, Option<String>)> = stmt
                .query_row(params![&grant.grant_id, id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            if let Some((sw_id, harness_code, model_id)) = row {
                let Some(harness) = HarnessKind::from_code(&harness_code) else {
                    continue;
                };
                if grant.allows_workspace(&sw_id)
                    && grant.allows_harness_and_model(harness, model_id.as_deref())
                {
                    let chain_harnesses = self.list_chain_harnesses_up_to(id)?;
                    if chain_harnesses
                        .iter()
                        .all(|&h| grant.allowed_harnesses.contains(&h))
                    {
                        out.push(id.to_string());
                    }
                }
            }
        }
        Ok(out)
    }

    /// Executes Peer RPC `list_threads` when `top_level_only = true` (`WO-142A`):
    /// authorizes first, builds the visible forest, filters strictly to top-level user-initiated
    /// roots BEFORE pagination (zero short pages), attaches per-root `thread_rollups`, and
    /// collects pending interactions across each returned root's visible subtree keyed by the
    /// actual thread ID.
    #[allow(clippy::too_many_arguments)]
    pub fn list_granted_top_level_threads(
        &self,
        host_id: &str,
        grant: &PeerPermissionGrant,
        shared_workspace_id: Option<&str>,
        search: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
        now_ms: i64,
    ) -> Result<ListRemoteThreadsResponse, StoreError> {
        let limit = limit.clamp(1, 100);
        let sw_filter = shared_workspace_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(sw) = sw_filter
            && !grant.allows_workspace(sw)
        {
            return Ok(ListRemoteThreadsResponse {
                host_id: host_id.to_string(),
                threads: Vec::new(),
                next_cursor: None,
                has_more: false,
                pending_interactions: Vec::new(),
                thread_rollups: BTreeMap::new(),
            });
        }

        let parsed_cursor: Option<(i64, String)> = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => {
                let Some((ts_str, id_str)) = raw.split_once(':') else {
                    return Err(StoreError::InvalidInput(format!(
                        "invalid_cursor: invalid thread pagination cursor '{raw}'"
                    )));
                };
                let ts = ts_str.parse::<i64>().map_err(|_| {
                    StoreError::InvalidInput(format!(
                        "invalid_cursor: invalid cursor timestamp in '{raw}'"
                    ))
                })?;
                if id_str.is_empty() {
                    return Err(StoreError::InvalidInput(format!(
                        "invalid_cursor: invalid cursor thread id in '{raw}'"
                    )));
                }
                Some((ts, id_str.to_string()))
            }
        };

        let graph = self.build_authorized_thread_graph(grant, sw_filter)?;
        let search_lower = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut eligible: Vec<usize> = graph
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                if node.category != ThreadNodeCategory::Main {
                    return false;
                }
                if let Some(ref q) = search_lower
                    && !node.title.to_lowercase().contains(q)
                {
                    return false;
                }
                true
            })
            .map(|(idx, _)| idx)
            .collect();

        eligible.sort_by(|&a, &b| {
            graph.nodes[b]
                .updated_at_ms
                .cmp(&graph.nodes[a].updated_at_ms)
                .then_with(|| graph.nodes[a].id.cmp(&graph.nodes[b].id))
        });

        let after_cursor: Vec<usize> = if let Some((c_ts, ref c_id)) = parsed_cursor {
            eligible
                .into_iter()
                .filter(|&idx| {
                    let n = &graph.nodes[idx];
                    n.updated_at_ms < c_ts || (n.updated_at_ms == c_ts && n.id.as_str() > c_id.as_str())
                })
                .collect()
        } else {
            eligible
        };

        const RESPONSE_ENVELOPE_OVERHEAD_BYTES: usize = 512;

        let mut threads = Vec::with_capacity(limit.min(after_cursor.len()));
        let mut thread_rollups = BTreeMap::new();
        let mut pending_interactions = Vec::new();
        let mut seen_pending = BTreeSet::new();
        let mut approx_bytes = RESPONSE_ENVELOPE_OVERHEAD_BYTES;
        let mut has_more = false;

        for (pos, &idx) in after_cursor.iter().enumerate() {
            if threads.len() >= limit {
                has_more = true;
                break;
            }
            let node = &graph.nodes[idx];
            let Some(meta) = self.get_thread_metadata_strict_harness(&node.id, now_ms)? else {
                continue;
            };
            let summary = build_safe_remote_summary(host_id, &graph, idx, &meta);
            let rollup = graph.rollup_for(idx);
            let rollup_dto = RemoteThreadRollup {
                creation_origin: node.creation_origin,
                is_delegated: node.is_delegated,
                direct_child_count: rollup.direct_child_count,
                child_count: rollup.child_count,
                running_child_count: rollup.running_child_count,
                attention_child_count: rollup.attention_child_count,
                automation_run_count: graph.automation_run_count_for(idx),
            };

            // Preserve pending approvals/questions across the root and all its visible descendants,
            // strictly attributing each interaction to its actual `thread_id`, under the unified
            // 3 MiB response frame budget (`P1-04`).
            let mut root_pending = Vec::new();
            let mut candidate_seen = BTreeSet::new();
            let mut bfs = VecDeque::new();
            bfs.push_back(idx);
            while let Some(cur) = bfs.pop_front() {
                let cur_node = &graph.nodes[cur];
                for pending in &cur_node.pending_refs {
                    let key = (cur_node.id.clone(), pending.id.clone());
                    if !seen_pending.contains(&key) && candidate_seen.insert(key) {
                        root_pending.push(RemotePendingInteraction {
                            host_id: host_id.to_string(),
                            shared_workspace_id: cur_node.shared_workspace_id.clone(),
                            thread_id: cur_node.id.clone(),
                            thread_title: cur_node.title.clone(),
                            harness: cur_node.harness,
                            interaction_id: pending.id.clone(),
                            kind: pending.kind,
                            summary: pending.summary.clone(),
                            updated_at_ms: cur_node.updated_at_ms,
                        });
                    }
                }
                for &child in &graph.children_by_parent[cur] {
                    bfs.push_back(child);
                }
            }
            root_pending.sort_by(|a, b| {
                a.thread_id
                    .cmp(&b.thread_id)
                    .then_with(|| a.interaction_id.cmp(&b.interaction_id))
            });

            let summary_bytes = serde_json::to_vec(&summary).map(|b| b.len()).unwrap_or(512);
            let rollup_bytes = serde_json::to_vec(&rollup_dto)
                .map(|b| b.len())
                .unwrap_or(256)
                + node.id.len()
                + 8;
            let base_entry_bytes = summary_bytes.saturating_add(rollup_bytes).saturating_add(4);
            let mut pending_bytes = 0usize;
            for item in &root_pending {
                let item_bytes = serde_json::to_vec(item)
                    .map(|b| b.len())
                    .unwrap_or(512)
                    .saturating_add(2);
                if RESPONSE_ENVELOPE_OVERHEAD_BYTES
                    .saturating_add(base_entry_bytes)
                    .saturating_add(item_bytes)
                    > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
                {
                    return Err(StoreError::InvalidInput(
                        "response_too_large: single pending interaction exceeds frame size budget"
                            .into(),
                    ));
                }
                pending_bytes = pending_bytes.saturating_add(item_bytes);
            }

            let entry_total_bytes = base_entry_bytes.saturating_add(pending_bytes);
            if approx_bytes.saturating_add(entry_total_bytes)
                > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            {
                if threads.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "response_too_large: top-level thread and descendant pending interactions exceed frame size budget"
                            .into(),
                    ));
                }
                has_more = true;
                break;
            }

            seen_pending.extend(candidate_seen);
            thread_rollups.insert(node.id.clone(), rollup_dto);
            threads.push(summary);
            pending_interactions.extend(root_pending);
            approx_bytes = approx_bytes.saturating_add(entry_total_bytes);

            if pos + 1 < after_cursor.len() && threads.len() >= limit {
                has_more = true;
                break;
            }
        }

        let next_cursor = if has_more {
            threads
                .last()
                .map(|s| format!("{}:{}", s.updated_at_ms, s.thread_id))
        } else {
            None
        };

        let resp = ListRemoteThreadsResponse {
            host_id: host_id.to_string(),
            threads,
            next_cursor,
            has_more,
            pending_interactions,
            thread_rollups,
        };
        let encoded_len = serde_json::to_vec(&resp).map(|b| b.len()).unwrap_or(0);
        if encoded_len > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES {
            return Err(StoreError::InvalidInput(
                "response_too_large: top-level threads response exceeds frame size budget".into(),
            ));
        }

        Ok(resp)
    }

    /// Executes Peer RPC `list_thread_index` (`view = main | children | attention | all`, `WO-142A`).
    ///
    /// Strictly enforces authorization BEFORE descendant rollup, filtering, counts, and pagination.
    pub fn list_granted_thread_index(
        &self,
        host_id: &str,
        grant: &PeerPermissionGrant,
        req: &ListThreadIndexParams,
        now_ms: i64,
    ) -> Result<ListThreadIndexResponse, StoreError> {
        const MAX_PENDING_INTERACTIONS_PER_PAGE: usize = 64;
        const RESPONSE_ENVELOPE_OVERHEAD_BYTES: usize = 512;

        let limit = req.limit.unwrap_or(20).clamp(1, 100);
        let sw_filter = req
            .shared_workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parent_filter = req
            .parent_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let search_trimmed = req.search.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let cursor_trimmed = req.cursor.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let pending_cursor_trimmed = req
            .pending_cursor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Validate mutually exclusive view parameter rules (Section 3.2).
        match req.view {
            ThreadIndexView::Main => {
                if parent_filter.is_some()
                    || req.origin_group.is_some()
                    || pending_cursor_trimmed.is_some()
                {
                    return Err(StoreError::InvalidInput(
                        "invalid_payload: view=main forbids parent_thread_id, origin_group, and pending_cursor".into(),
                    ));
                }
            }
            ThreadIndexView::Children => {
                if parent_filter.is_none()
                    || req.origin_group.is_some()
                    || pending_cursor_trimmed.is_some()
                {
                    return Err(StoreError::InvalidInput(
                        "invalid_payload: view=children requires parent_thread_id and forbids origin_group/pending_cursor".into(),
                    ));
                }
            }
            ThreadIndexView::Attention => {
                if parent_filter.is_some()
                    || search_trimmed.is_some()
                    || req.origin_group.is_some()
                    || req.status.is_some()
                {
                    return Err(StoreError::InvalidInput(
                        "invalid_payload: view=attention forbids parent_thread_id, search, origin_group, and status".into(),
                    ));
                }
                if pending_cursor_trimmed.is_some() && cursor_trimmed.is_some() {
                    return Err(StoreError::InvalidInput(
                        "invalid_payload: pending_cursor cannot be combined with cursor".into(),
                    ));
                }
            }
            ThreadIndexView::All => {
                if parent_filter.is_some() || pending_cursor_trimmed.is_some() {
                    return Err(StoreError::InvalidInput(
                        "invalid_payload: view=all forbids parent_thread_id and pending_cursor"
                            .into(),
                    ));
                }
            }
        }

        if let Some(sw) = sw_filter
            && !grant.allows_workspace(sw)
        {
            return Ok(ListThreadIndexResponse {
                host_id: host_id.to_string(),
                rows: Vec::new(),
                next_cursor: None,
                has_more: false,
                attention_thread_count: (req.view == ThreadIndexView::Main && cursor_trimmed.is_none())
                    .then_some(0),
                unclassified_count: (req.view == ThreadIndexView::Main && cursor_trimmed.is_none())
                    .then_some(0),
                automation_count: (req.view == ThreadIndexView::Main && cursor_trimmed.is_none())
                    .then_some(0),
            });
        }

        let scope_hash = compute_thread_index_scope_hash(
            grant,
            req.view,
            sw_filter,
            parent_filter,
            search_trimmed,
            req.origin_group,
            req.status,
            req.harness,
        );

        let graph = self.build_authorized_thread_graph(grant, sw_filter)?;

        // Dedicated pending_cursor continuation for a single attention thread (Section 3.3 #5).
        if let Some(raw_pc) = pending_cursor_trimmed {
            let pc = decode_pending_cursor(raw_pc, &scope_hash)?;
            let Some(&idx) = graph.id_to_idx.get(&pc.thread_id) else {
                return Ok(ListThreadIndexResponse {
                    host_id: host_id.to_string(),
                    rows: Vec::new(),
                    next_cursor: None,
                    has_more: false,
                    attention_thread_count: None,
                    unclassified_count: None,
                    automation_count: None,
                });
            };
            let node = &graph.nodes[idx];
            if !node.is_attention || req.harness.is_some_and(|h| node.harness != h) {
                return Ok(ListThreadIndexResponse {
                    host_id: host_id.to_string(),
                    rows: Vec::new(),
                    next_cursor: None,
                    has_more: false,
                    attention_thread_count: None,
                    unclassified_count: None,
                    automation_count: None,
                });
            }
            let Some(meta) = self.get_thread_metadata_strict_harness(&node.id, now_ms)? else {
                return Ok(ListThreadIndexResponse {
                    host_id: host_id.to_string(),
                    rows: Vec::new(),
                    next_cursor: None,
                    has_more: false,
                    attention_thread_count: None,
                    unclassified_count: None,
                    automation_count: None,
                });
            };
            let base_row = build_index_row(
                host_id,
                grant,
                &graph,
                idx,
                &meta,
                Vec::new(),
                false,
                None,
            );
            let base_row_bytes = serde_json::to_vec(&base_row)
                .map(|b| b.len())
                .unwrap_or(1024);
            let pending_budget = MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
                .saturating_sub(RESPONSE_ENVELOPE_OVERHEAD_BYTES)
                .saturating_sub(base_row_bytes)
                .saturating_sub(256);
            if pending_budget == 0 {
                return Err(StoreError::InvalidInput(
                    "response_too_large: single thread index row exceeds frame size budget".into(),
                ));
            }
            let (slice, pending_more, next_pending_cursor, _) =
                slice_pending_interactions_budgeted(
                    host_id,
                    node,
                    &meta.pending_interactions,
                    Some(&pc.after_interaction_id),
                    MAX_PENDING_INTERACTIONS_PER_PAGE,
                    pending_budget,
                    &scope_hash,
                    true,
                )?;
            let row = build_index_row(
                host_id,
                grant,
                &graph,
                idx,
                &meta,
                slice,
                pending_more,
                next_pending_cursor,
            );
            let resp = ListThreadIndexResponse {
                host_id: host_id.to_string(),
                rows: vec![row],
                next_cursor: None,
                has_more: false,
                attention_thread_count: None,
                unclassified_count: None,
                automation_count: None,
            };
            let encoded_len = serde_json::to_vec(&resp).map(|b| b.len()).unwrap_or(0);
            if encoded_len > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES {
                return Err(StoreError::InvalidInput(
                    "response_too_large: pending_cursor response exceeds frame size budget".into(),
                ));
            }
            return Ok(resp);
        }

        let decoded_cursor = match cursor_trimmed {
            Some(raw) => Some(decode_index_cursor(raw, &scope_hash)?),
            None => None,
        };

        // Compute global authorized counts for `view=main` first page (independent of limit).
        let (attention_thread_count, unclassified_count, automation_count) =
            if req.view == ThreadIndexView::Main && decoded_cursor.is_none() {
                let mut attention_cnt = 0usize;
                let mut unclassified_cnt = 0usize;
                let mut automation_cnt = 0usize;
                for node in &graph.nodes {
                    if node.is_attention {
                        attention_cnt += 1;
                    }
                    match node.category {
                        ThreadNodeCategory::Unclassified => unclassified_cnt += 1,
                        ThreadNodeCategory::Automation => automation_cnt += 1,
                        ThreadNodeCategory::Main | ThreadNodeCategory::Delegated => {}
                    }
                }
                (
                    Some(attention_cnt),
                    Some(unclassified_cnt),
                    Some(automation_cnt),
                )
            } else {
                (None, None, None)
            };

        let search_lower = search_trimmed.map(str::to_lowercase);

        // Select matching candidate indices BEFORE pagination.
        let mut candidates: Vec<usize> = match req.view {
            ThreadIndexView::Main => graph
                .nodes
                .iter()
                .enumerate()
                .filter(|&(idx, node)| {
                    if node.category != ThreadNodeCategory::Main {
                        return false;
                    }
                    if let Some(h) = req.harness
                        && node.harness != h
                    {
                        return false;
                    }
                    if let Some(ref q) = search_lower
                        && !node.title.to_lowercase().contains(q)
                    {
                        return false;
                    }
                    let rollup = graph.rollup_for(idx);
                    match req.status {
                        Some(ThreadStatusFilter::Running) => {
                            node.is_running || rollup.running_child_count > 0
                        }
                        Some(ThreadStatusFilter::Attention) => {
                            node.is_attention || rollup.attention_child_count > 0
                        }
                        None => true,
                    }
                })
                .map(|(idx, _)| idx)
                .collect(),
            ThreadIndexView::Children => {
                let parent_id = parent_filter.expect("validated parent_thread_id");
                let Some(&parent_idx) = graph.id_to_idx.get(parent_id) else {
                    return Ok(ListThreadIndexResponse {
                        host_id: host_id.to_string(),
                        rows: Vec::new(),
                        next_cursor: None,
                        has_more: false,
                        attention_thread_count: None,
                        unclassified_count: None,
                        automation_count: None,
                    });
                };
                graph.children_by_parent[parent_idx]
                    .iter()
                    .copied()
                    .filter(|&idx| {
                        let node = &graph.nodes[idx];
                        if let Some(h) = req.harness
                            && node.harness != h
                        {
                            return false;
                        }
                        if let Some(ref q) = search_lower
                            && !node.title.to_lowercase().contains(q)
                        {
                            return false;
                        }
                        let rollup = graph.rollup_for(idx);
                        match req.status {
                            Some(ThreadStatusFilter::Running) => {
                                node.is_running || rollup.running_child_count > 0
                            }
                            Some(ThreadStatusFilter::Attention) => {
                                node.is_attention || rollup.attention_child_count > 0
                            }
                            None => true,
                        }
                    })
                    .collect()
            }
            ThreadIndexView::Attention => graph
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    if !node.is_attention {
                        return false;
                    }
                    if let Some(h) = req.harness
                        && node.harness != h
                    {
                        return false;
                    }
                    true
                })
                .map(|(idx, _)| idx)
                .collect(),
            ThreadIndexView::All => graph
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    if let Some(group) = req.origin_group {
                        let matches_group = match group {
                            ThreadOriginGroup::Unclassified => {
                                node.category == ThreadNodeCategory::Unclassified
                            }
                            ThreadOriginGroup::Automation => {
                                node.category == ThreadNodeCategory::Automation
                            }
                            ThreadOriginGroup::Delegated => {
                                node.category == ThreadNodeCategory::Delegated
                            }
                        };
                        if !matches_group {
                            return false;
                        }
                    }
                    if let Some(h) = req.harness
                        && node.harness != h
                    {
                        return false;
                    }
                    if let Some(ref q) = search_lower {
                        let matches_title = node.title.to_lowercase().contains(q);
                        let matches_harness = node.harness.code().to_lowercase().contains(q);
                        let matches_model = node
                            .model_id
                            .as_deref()
                            .is_some_and(|m| m.to_lowercase().contains(q));
                        let matches_ws = node.workspace_name.to_lowercase().contains(q);
                        if !matches_title && !matches_harness && !matches_model && !matches_ws {
                            return false;
                        }
                    }
                    match req.status {
                        Some(ThreadStatusFilter::Running) => node.is_running,
                        Some(ThreadStatusFilter::Attention) => node.is_attention,
                        None => true,
                    }
                })
                .map(|(idx, _)| idx)
                .collect(),
        };

        // Deterministic keyset ordering:
        // - `attention`: `id ASC` so volatile updated_at_ms never starves older pending threads.
        // - `main` / `children` / `all`: `updated_at_ms DESC, id ASC`.
        if req.view == ThreadIndexView::Attention {
            candidates.sort_by(|&a, &b| graph.nodes[a].id.cmp(&graph.nodes[b].id));
        } else {
            candidates.sort_by(|&a, &b| {
                graph.nodes[b]
                    .updated_at_ms
                    .cmp(&graph.nodes[a].updated_at_ms)
                    .then_with(|| graph.nodes[a].id.cmp(&graph.nodes[b].id))
            });
        }

        let after_cursor: Vec<usize> = if let Some(ref cur) = decoded_cursor {
            if req.view == ThreadIndexView::Attention {
                candidates
                    .into_iter()
                    .filter(|&idx| graph.nodes[idx].id.as_str() > cur.thread_id.as_str())
                    .collect()
            } else {
                let c_ts = cur.updated_at_ms.unwrap_or(i64::MAX);
                candidates
                    .into_iter()
                    .filter(|&idx| {
                        let n = &graph.nodes[idx];
                        n.updated_at_ms < c_ts
                            || (n.updated_at_ms == c_ts && n.id.as_str() > cur.thread_id.as_str())
                    })
                    .collect()
            }
        } else {
            candidates
        };

        let mut rows = Vec::with_capacity(limit.min(after_cursor.len()));
        let mut approx_bytes = RESPONSE_ENVELOPE_OVERHEAD_BYTES;
        let mut has_more = false;

        for (pos, &idx) in after_cursor.iter().enumerate() {
            if rows.len() >= limit {
                has_more = true;
                break;
            }
            let node = &graph.nodes[idx];
            let Some(meta) = self.get_thread_metadata_strict_harness(&node.id, now_ms)? else {
                continue;
            };
            let base_row = build_index_row(
                host_id,
                grant,
                &graph,
                idx,
                &meta,
                Vec::new(),
                false,
                None,
            );
            let base_row_bytes = serde_json::to_vec(&base_row)
                .map(|b| b.len())
                .unwrap_or(1024)
                .saturating_add(4);
            if approx_bytes.saturating_add(base_row_bytes) > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            {
                if rows.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "response_too_large: single thread index row exceeds frame size budget"
                            .into(),
                    ));
                }
                has_more = true;
                break;
            }

            let (pending_slice, pending_more, pending_cursor) =
                if req.view == ThreadIndexView::Attention && !meta.pending_interactions.is_empty() {
                    let pending_budget = MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
                        .saturating_sub(approx_bytes)
                        .saturating_sub(base_row_bytes)
                        .saturating_sub(256);
                    if pending_budget == 0 {
                        if rows.is_empty() {
                            return Err(StoreError::InvalidInput(
                                "response_too_large: single pending interaction exceeds frame size budget"
                                    .into(),
                            ));
                        }
                        has_more = true;
                        break;
                    }
                    let (slice, more, p_cursor, _) = slice_pending_interactions_budgeted(
                        host_id,
                        node,
                        &meta.pending_interactions,
                        None,
                        MAX_PENDING_INTERACTIONS_PER_PAGE,
                        pending_budget,
                        &scope_hash,
                        rows.is_empty(),
                    )?;
                    if !rows.is_empty() && slice.is_empty() && more {
                        has_more = true;
                        break;
                    }
                    (slice, more, p_cursor)
                } else {
                    (Vec::new(), false, None)
                };

            let row = build_index_row(
                host_id,
                grant,
                &graph,
                idx,
                &meta,
                pending_slice,
                pending_more,
                pending_cursor,
            );
            let row_bytes = serde_json::to_vec(&row)
                .map(|b| b.len())
                .unwrap_or(1024)
                .saturating_add(2);
            if rows.is_empty()
                && approx_bytes.saturating_add(row_bytes) > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            {
                return Err(StoreError::InvalidInput(
                    "response_too_large: single thread index row exceeds frame size budget".into(),
                ));
            }
            if !rows.is_empty()
                && approx_bytes.saturating_add(row_bytes) > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            {
                has_more = true;
                break;
            }
            approx_bytes = approx_bytes.saturating_add(row_bytes);
            rows.push(row);
            if pos + 1 < after_cursor.len() && rows.len() >= limit {
                has_more = true;
                break;
            }
        }

        let next_cursor = if has_more {
            rows.last().map(|last_row| {
                encode_index_cursor(&ThreadIndexCursorPayload {
                    v: 1,
                    scope_hash: scope_hash.clone(),
                    updated_at_ms: (req.view != ThreadIndexView::Attention)
                        .then_some(last_row.summary.updated_at_ms),
                    thread_id: last_row.summary.thread_id.clone(),
                })
            })
        } else {
            None
        };

        let resp = ListThreadIndexResponse {
            host_id: host_id.to_string(),
            rows,
            next_cursor,
            has_more,
            attention_thread_count,
            unclassified_count,
            automation_count,
        };
        let encoded_len = serde_json::to_vec(&resp).map(|b| b.len()).unwrap_or(0);
        if encoded_len > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES {
            return Err(StoreError::InvalidInput(
                "response_too_large: thread index response exceeds frame size budget".into(),
            ));
        }

        Ok(resp)
    }

    fn build_authorized_thread_graph(
        &self,
        grant: &PeerPermissionGrant,
        sw_filter: Option<&str>,
    ) -> Result<AuthorizedThreadGraph, StoreError> {
        if grant.allowed_workspace_ids.is_empty() || grant.allowed_harnesses.is_empty() {
            return Ok(AuthorizedThreadGraph::empty());
        }
        let mut stmt = self.conn.prepare(
            "SELECT
                t.id,
                sw.shared_workspace_id,
                t.project_id,
                p.name,
                t.title,
                t.harness,
                t.model_id,
                t.status_kind,
                t.pending_count,
                t.pending_interactions_json,
                t.updated_at_ms,
                t.parent_thread_id,
                t.delegation_request_id,
                t.creation_origin,
                t.automation_id,
                EXISTS(
                    SELECT 1 FROM delegation_requests dr
                    WHERE dr.target_host_id IS NULL
                      AND dr.child_thread_id = t.id
                ),
                (SELECT dr.id
                 FROM delegation_requests dr
                 WHERE dr.target_host_id IS NULL
                   AND dr.child_thread_id = t.id
                   AND dr.workspace_id = t.project_id
                   AND (t.delegation_request_id IS NULL
                        OR TRIM(t.delegation_request_id) = ''
                        OR dr.id = t.delegation_request_id
                        OR dr.request_id = t.delegation_request_id)
                 ORDER BY dr.updated_at_ms DESC
                 LIMIT 1),
                (SELECT dr.phase
                 FROM delegation_requests dr
                 WHERE dr.target_host_id IS NULL
                   AND dr.child_thread_id = t.id
                   AND dr.workspace_id = t.project_id
                   AND (t.delegation_request_id IS NULL
                        OR TRIM(t.delegation_request_id) = ''
                        OR dr.id = t.delegation_request_id
                        OR dr.request_id = t.delegation_request_id)
                 ORDER BY dr.updated_at_ms DESC
                 LIMIT 1),
                (SELECT dr.harness
                 FROM delegation_requests dr
                 WHERE dr.target_host_id IS NULL
                   AND dr.child_thread_id = t.id
                   AND dr.workspace_id = t.project_id
                   AND (t.delegation_request_id IS NULL
                        OR TRIM(t.delegation_request_id) = ''
                        OR dr.id = t.delegation_request_id
                        OR dr.request_id = t.delegation_request_id)
                 ORDER BY dr.updated_at_ms DESC
                 LIMIT 1)
             FROM threads t
             INNER JOIN shared_workspaces sw ON sw.project_id = t.project_id AND sw.enabled = 1
             INNER JOIN projects p ON p.id = t.project_id
             INNER JOIN peer_grant_workspaces pgw
                 ON pgw.grant_id = ?1
                AND pgw.shared_workspace_id = sw.shared_workspace_id
                AND pgw.project_id = sw.project_id
             WHERE t.archived_at_ms IS NULL
               AND t.is_handoff_head = 1
               AND (?2 IS NULL OR sw.shared_workspace_id = ?2)",
        )?;

        let rows = stmt.query_map(params![&grant.grant_id, sw_filter], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, Option<String>>(14)?,
                row.get::<_, i64>(15)? != 0,
                row.get::<_, Option<String>>(16)?,
                row.get::<_, Option<String>>(17)?,
                row.get::<_, Option<String>>(18)?,
            ))
        })?;

        let mut nodes = Vec::new();
        for row in rows {
            let (
                id,
                shared_workspace_id,
                project_id,
                workspace_name,
                title,
                harness_code,
                model_id,
                status_kind,
                pending_count,
                pending_interactions_json,
                updated_at_ms,
                parent_thread_id,
                delegation_request_id,
                creation_origin_raw,
                automation_id,
                has_local_delegation_child,
                local_dr_id,
                local_dr_phase_code,
                local_dr_harness_code,
            ) = row?;

            let Some(harness) = HarnessKind::from_code(&harness_code) else {
                continue;
            };
            if !grant.allows_workspace(&shared_workspace_id)
                || !grant.allows_harness_and_model(harness, model_id.as_deref())
            {
                continue;
            }
            let chain_harnesses = self.list_chain_harnesses_up_to(&id)?;
            if chain_harnesses
                .iter()
                .any(|&h| !grant.allowed_harnesses.contains(&h))
            {
                continue;
            }

            let clean_parent = parent_thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let clean_delegation = delegation_request_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let clean_automation_id = automation_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            // Project ONLY verified local-target delegation records permitted under `grant` (`P1-02`).
            let dr_harness_allowed = local_dr_harness_code
                .as_deref()
                .and_then(HarnessKind::from_code)
                .is_some_and(|h| grant.allowed_harnesses.contains(&h));
            let (verified_delegation_id, verified_delegation_phase) = if dr_harness_allowed {
                (
                    local_dr_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    local_dr_phase_code
                        .as_deref()
                        .and_then(DelegationPhase::from_code),
                )
            } else {
                (None, None)
            };

            let creation_origin = ThreadCreationOrigin::from_code(&creation_origin_raw);
            let is_delegated = clean_parent.is_some()
                || clean_delegation.is_some()
                || creation_origin.is_delegated()
                || has_local_delegation_child;
            let category = if is_delegated {
                ThreadNodeCategory::Delegated
            } else if creation_origin.is_automation() {
                ThreadNodeCategory::Automation
            } else if creation_origin.is_user_initiated() {
                ThreadNodeCategory::Main
            } else {
                ThreadNodeCategory::Unclassified
            };

            let is_running = status_kind.eq_ignore_ascii_case("running");
            let pending_refs: Vec<PendingInteractionRef> =
                serde_json::from_str(&pending_interactions_json).unwrap_or_default();
            let is_attention = status_kind.eq_ignore_ascii_case("needs_attention")
                || !pending_refs.is_empty()
                || pending_count > 0;

            nodes.push(AuthorizedThreadNode {
                id,
                shared_workspace_id,
                project_id,
                workspace_name,
                title,
                harness,
                model_id,
                status_kind,
                updated_at_ms,
                clean_parent,
                verified_delegation_id,
                verified_delegation_phase,
                creation_origin,
                clean_automation_id,
                is_delegated,
                category,
                is_running,
                is_attention,
                pending_refs,
            });
        }

        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
        for (idx, node) in nodes.iter().enumerate() {
            id_to_idx.insert(node.id.clone(), idx);
        }

        let mut visible_parent: Vec<Option<usize>> = nodes
            .iter()
            .enumerate()
            .map(|(idx, node)| {
                node.clean_parent
                    .as_deref()
                    .and_then(|pid| id_to_idx.get(pid).copied())
                    .filter(|&p_idx| p_idx != idx)
            })
            .collect();

        // Break any cycles in O(V) via 3-color iterative traversal, detaching every node inside a
        // cycle without promoting any of them to Main (`is_delegated` remains true).
        let mut color = vec![0u8; nodes.len()];
        for start in 0..nodes.len() {
            if color[start] != 0 {
                continue;
            }
            let mut path = Vec::new();
            let mut cur = Some(start);
            while let Some(u) = cur {
                match color[u] {
                    0 => {
                        color[u] = 1;
                        path.push(u);
                        cur = visible_parent[u];
                    }
                    1 => {
                        if let Some(pos) = path.iter().position(|&x| x == u) {
                            for &cycle_node in &path[pos..] {
                                visible_parent[cycle_node] = None;
                            }
                        }
                        break;
                    }
                    _ => break,
                }
            }
            for u in path {
                color[u] = 2;
            }
        }

        let mut children_by_parent: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        let mut roots: Vec<usize> = Vec::new();
        for (idx, p) in visible_parent.iter().enumerate() {
            match p {
                Some(parent_idx) => children_by_parent[*parent_idx].push(idx),
                None => roots.push(idx),
            }
        }

        // Iterative post-order traversal to aggregate descendant counts once per node in O(V).
        let mut post_order: Vec<usize> = Vec::with_capacity(nodes.len());
        let mut stack: Vec<(usize, bool)> = roots.iter().rev().map(|&r| (r, false)).collect();
        while let Some((u, expanded)) = stack.pop() {
            if expanded {
                post_order.push(u);
            } else {
                stack.push((u, true));
                for &child in children_by_parent[u].iter().rev() {
                    stack.push((child, false));
                }
            }
        }

        let mut rollups: Vec<NodeRollup> = vec![NodeRollup::default(); nodes.len()];
        for u in post_order {
            let mut direct = 0usize;
            let mut total = 0usize;
            let mut running = 0usize;
            let mut attention = 0usize;
            let mut auto_desc = 0usize;
            for &c in &children_by_parent[u] {
                direct += 1;
                let cr = &rollups[c];
                total += 1 + cr.child_count;
                running += usize::from(nodes[c].is_running) + cr.running_child_count;
                attention += usize::from(nodes[c].is_attention) + cr.attention_child_count;
                auto_desc += usize::from(nodes[c].creation_origin.is_automation())
                    + cr.automation_descendant_count;
            }
            rollups[u] = NodeRollup {
                direct_child_count: direct,
                child_count: total,
                running_child_count: running,
                attention_child_count: attention,
                automation_descendant_count: auto_desc,
            };
        }

        let mut automation_group_counts: HashMap<(String, String), usize> = HashMap::new();
        for node in &nodes {
            if let Some(ref aid) = node.clean_automation_id {
                *automation_group_counts
                    .entry((node.project_id.clone(), aid.clone()))
                    .or_insert(0) += 1;
            }
        }

        Ok(AuthorizedThreadGraph {
            nodes,
            id_to_idx,
            visible_parent,
            children_by_parent,
            rollups,
            automation_group_counts,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadNodeCategory {
    Main,
    Delegated,
    Automation,
    Unclassified,
}

#[derive(Debug, Clone, Copy, Default)]
struct NodeRollup {
    direct_child_count: usize,
    child_count: usize,
    running_child_count: usize,
    attention_child_count: usize,
    automation_descendant_count: usize,
}

struct AuthorizedThreadNode {
    id: String,
    shared_workspace_id: String,
    project_id: String,
    workspace_name: String,
    title: String,
    harness: HarnessKind,
    model_id: Option<String>,
    status_kind: String,
    updated_at_ms: i64,
    clean_parent: Option<String>,
    verified_delegation_id: Option<String>,
    verified_delegation_phase: Option<DelegationPhase>,
    creation_origin: ThreadCreationOrigin,
    clean_automation_id: Option<String>,
    is_delegated: bool,
    category: ThreadNodeCategory,
    is_running: bool,
    is_attention: bool,
    pending_refs: Vec<PendingInteractionRef>,
}

struct AuthorizedThreadGraph {
    nodes: Vec<AuthorizedThreadNode>,
    id_to_idx: HashMap<String, usize>,
    visible_parent: Vec<Option<usize>>,
    children_by_parent: Vec<Vec<usize>>,
    rollups: Vec<NodeRollup>,
    automation_group_counts: HashMap<(String, String), usize>,
}

impl AuthorizedThreadGraph {
    fn empty() -> Self {
        Self {
            nodes: Vec::new(),
            id_to_idx: HashMap::new(),
            visible_parent: Vec::new(),
            children_by_parent: Vec::new(),
            rollups: Vec::new(),
            automation_group_counts: HashMap::new(),
        }
    }

    fn rollup_for(&self, idx: usize) -> NodeRollup {
        self.rollups.get(idx).copied().unwrap_or_default()
    }

    fn automation_run_count_for(&self, idx: usize) -> usize {
        let node = &self.nodes[idx];
        if let Some(ref aid) = node.clean_automation_id {
            self.automation_group_counts
                .get(&(node.project_id.clone(), aid.clone()))
                .copied()
                .unwrap_or(1)
        } else {
            self.rollup_for(idx).automation_descendant_count
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThreadIndexCursorPayload {
    v: u8,
    scope_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at_ms: Option<i64>,
    thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingInteractionsCursorPayload {
    v: u8,
    scope_hash: String,
    thread_id: String,
    after_interaction_id: String,
}

#[allow(clippy::too_many_arguments)]
fn compute_thread_index_scope_hash(
    grant: &PeerPermissionGrant,
    view: ThreadIndexView,
    sw_filter: Option<&str>,
    parent_filter: Option<&str>,
    search_trimmed: Option<&str>,
    origin_group: Option<ThreadOriginGroup>,
    status: Option<ThreadStatusFilter>,
    harness: Option<HarnessKind>,
) -> String {
    let raw = serde_json::json!({
        "grant_id": grant.grant_id,
        "grant_version": grant.version,
        "view": view.as_str(),
        "sw": sw_filter,
        "parent": parent_filter,
        "search": search_trimmed,
        "origin_group": origin_group.map(ThreadOriginGroup::as_str),
        "status": status.map(ThreadStatusFilter::as_str),
        "harness": harness.map(HarnessKind::code),
    })
    .to_string();
    sha256_hex(raw.as_bytes())[..32].to_string()
}

fn encode_index_cursor(payload: &ThreadIndexCursorPayload) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_index_cursor(
    raw: &str,
    expected_scope_hash: &str,
) -> Result<ThreadIndexCursorPayload, StoreError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| StoreError::InvalidInput("invalid_cursor: malformed index cursor".into()))?;
    let parsed: ThreadIndexCursorPayload = serde_json::from_slice(&bytes)
        .map_err(|_| StoreError::InvalidInput("invalid_cursor: malformed index cursor payload".into()))?;
    if parsed.v != 1
        || parsed.thread_id.trim().is_empty()
        || !constant_time_eq_ascii(&parsed.scope_hash, expected_scope_hash)
    {
        return Err(StoreError::InvalidInput(
            "invalid_cursor: index cursor does not match current query or grant version".into(),
        ));
    }
    Ok(parsed)
}

fn encode_pending_cursor(payload: &PendingInteractionsCursorPayload) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_pending_cursor(
    raw: &str,
    expected_scope_hash: &str,
) -> Result<PendingInteractionsCursorPayload, StoreError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| StoreError::InvalidInput("invalid_cursor: malformed pending_cursor".into()))?;
    let parsed: PendingInteractionsCursorPayload = serde_json::from_slice(&bytes).map_err(|_| {
        StoreError::InvalidInput("invalid_cursor: malformed pending_cursor payload".into())
    })?;
    if parsed.v != 1
        || parsed.thread_id.trim().is_empty()
        || parsed.after_interaction_id.trim().is_empty()
        || !constant_time_eq_ascii(&parsed.scope_hash, expected_scope_hash)
    {
        return Err(StoreError::InvalidInput(
            "invalid_cursor: pending_cursor does not match current query or grant version".into(),
        ));
    }
    Ok(parsed)
}

#[allow(clippy::too_many_arguments)]
fn slice_pending_interactions_budgeted(
    host_id: &str,
    node: &AuthorizedThreadNode,
    pending_refs: &[PendingInteractionRef],
    after_interaction_id: Option<&str>,
    max_items: usize,
    byte_budget: usize,
    scope_hash: &str,
    fail_if_first_exceeds: bool,
) -> Result<(Vec<RemotePendingInteraction>, bool, Option<String>, usize), StoreError> {
    let mut sorted: Vec<&PendingInteractionRef> = pending_refs.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let filtered: Vec<&PendingInteractionRef> = match after_interaction_id {
        Some(after) => sorted
            .into_iter()
            .filter(|p| p.id.as_str() > after)
            .collect(),
        None => sorted,
    };

    let mut items = Vec::with_capacity(filtered.len().min(max_items));
    let mut used_bytes = 0usize;
    let mut truncated_by_budget = false;

    for pending in filtered.iter().take(max_items) {
        let item = RemotePendingInteraction {
            host_id: host_id.to_string(),
            shared_workspace_id: node.shared_workspace_id.clone(),
            thread_id: node.id.clone(),
            thread_title: node.title.clone(),
            harness: node.harness,
            interaction_id: pending.id.clone(),
            kind: pending.kind,
            summary: pending.summary.clone(),
            updated_at_ms: node.updated_at_ms,
        };
        let item_bytes = serde_json::to_vec(&item)
            .map(|b| b.len())
            .unwrap_or(512)
            .saturating_add(2);
        if used_bytes.saturating_add(item_bytes) > byte_budget {
            if items.is_empty() {
                if fail_if_first_exceeds {
                    return Err(StoreError::InvalidInput(
                        "response_too_large: single pending interaction exceeds frame size budget"
                            .into(),
                    ));
                }
                return Ok((Vec::new(), true, None, 0));
            }
            truncated_by_budget = true;
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        items.push(item);
    }

    let pending_more = truncated_by_budget || filtered.len() > items.len();
    let next_cursor = if pending_more {
        items.last().map(|last| {
            encode_pending_cursor(&PendingInteractionsCursorPayload {
                v: 1,
                scope_hash: scope_hash.to_string(),
                thread_id: node.id.clone(),
                after_interaction_id: last.interaction_id.clone(),
            })
        })
    } else {
        None
    };
    Ok((items, pending_more, next_cursor, used_bytes))
}

fn build_safe_remote_summary(
    host_id: &str,
    graph: &AuthorizedThreadGraph,
    idx: usize,
    meta: &crate::model::ThreadSummary,
) -> RemoteThreadSummary {
    let node = &graph.nodes[idx];
    let mut summary =
        RemoteThreadSummary::from_local_summary(host_id, &node.shared_workspace_id, meta);
    if graph.visible_parent[idx].is_none() {
        summary.parent_thread_id = None;
    }
    // Hide unverified or non-local delegation metadata (`P1-02`).
    summary.delegation_request_id = node.verified_delegation_id.clone();
    summary.delegation_phase = node.verified_delegation_phase;
    summary
}

#[allow(clippy::too_many_arguments)]
fn build_index_row(
    host_id: &str,
    grant: &PeerPermissionGrant,
    graph: &AuthorizedThreadGraph,
    idx: usize,
    meta: &crate::model::ThreadSummary,
    pending_interactions: Vec<RemotePendingInteraction>,
    pending_more: bool,
    pending_cursor: Option<String>,
) -> RemoteThreadIndexRow {
    let node = &graph.nodes[idx];
    let summary = build_safe_remote_summary(host_id, graph, idx, meta);
    let rollup = graph.rollup_for(idx);
    let automation_group_key = node.clean_automation_id.as_ref().map(|aid| {
        let digest = sha256_hex(format!("{}:{}:{}", grant.grant_id, node.project_id, aid).as_bytes());
        format!("ag-{}", &digest[..24])
    });
    RemoteThreadIndexRow {
        summary,
        creation_origin: node.creation_origin,
        is_delegated: node.is_delegated,
        direct_child_count: rollup.direct_child_count,
        child_count: rollup.child_count,
        running_child_count: rollup.running_child_count,
        attention_child_count: rollup.attention_child_count,
        automation_run_count: graph.automation_run_count_for(idx),
        automation_group_key,
        pending_interactions,
        pending_more,
        pending_cursor,
    }
}
