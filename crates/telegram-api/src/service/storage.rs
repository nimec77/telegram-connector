//! Durable account generations and per-client grants under one private root.

use crate::contracts::groups::GroupRef;
use crate::contracts::{GrantSnapshot, GrantUpdate, ReadGrant};
use libsql::{Builder, Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use telegram_core::telegram::session_storage::prepare_private_database;
use tokio::sync::Mutex;

pub(super) const LINK_RETENTION_SECONDS: u64 = 86_400;
const SESSION_FILE: &str = "session.db";
const DIRECT_MARKER: &str = "telegram-direct.v1";
const JOIN_MARKER: &str = "telegram-joins.v1";

const SCHEMA: &str = "
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS generations (
    id TEXT PRIMARY KEY,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('starting', 'verifying', 'active', 'pending', 'logged_out', 'manual')),
    telegram_id INTEGER,
    retired_at INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS one_local_owner ON generations(issuer, subject)
    WHERE state IN ('starting', 'verifying', 'active');
CREATE UNIQUE INDEX IF NOT EXISTS one_telegram_owner ON generations(telegram_id)
    WHERE state = 'active';
CREATE TABLE IF NOT EXISTS grants (
    generation TEXT NOT NULL REFERENCES generations(id),
    client TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    read_scope TEXT NOT NULL,
    send_enabled INTEGER NOT NULL CHECK (send_enabled IN (0, 1)),
    PRIMARY KEY (generation, client)
) STRICT;
CREATE TABLE IF NOT EXISTS eligible_content (
    channel_id TEXT PRIMARY KEY
) STRICT;
PRAGMA user_version = 1;
COMMIT;
";

// Logout deletes the generation and its consent. Operation IDs must remain
// reserved across relinks until the delivery evidence expires.
const GROUP_SEND_SCHEMA: &str = "
CREATE TABLE group_send_grants (
    generation TEXT NOT NULL REFERENCES generations(id) ON DELETE CASCADE,
    client TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    group_refs TEXT NOT NULL,
    PRIMARY KEY (generation, client)
) STRICT;
CREATE TABLE group_send_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    key_check BLOB NOT NULL CHECK (length(key_check) = 32),
    clock_floor INTEGER NOT NULL
) STRICT;
CREATE TABLE group_send_operations (
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    client TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    group_ref TEXT NOT NULL,
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    reserved_at INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('reserved', 'dispatching', 'terminal')),
    outcome TEXT,
    expires_at INTEGER,
    PRIMARY KEY (issuer, subject, client, operation_id),
    CHECK ((state = 'terminal') = (outcome IS NOT NULL)),
    CHECK ((state = 'terminal') = (expires_at IS NOT NULL))
) STRICT;
CREATE INDEX group_send_generation ON group_send_operations(generation);
CREATE INDEX group_send_expiry ON group_send_operations(expires_at);
CREATE INDEX group_send_pending ON group_send_operations(reserved_at) WHERE expires_at IS NULL;
PRAGMA user_version = 4;
";

/// Account metadata or lifecycle failure with no secret-bearing source payload.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("account storage unavailable")]
    Unavailable,
    #[error("account state conflict")]
    Conflict,
    #[error("linked account unavailable")]
    Missing,
    #[error("invalid grant")]
    InvalidGrant,
    #[error("data root is already locked")]
    RootLocked,
}

/// Immutable generation key and its server-assigned session path.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct AccountGeneration {
    id: String,
    path: PathBuf,
}

impl AccountGeneration {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// Path assigned to this generation exclusively.
    pub fn session_file(&self) -> &Path {
        &self.path
    }
}

/// Safe account-page view of local linking and retired session cleanup.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Unlinked,
    Linking,
    Linked,
    RevocationPending,
    ManualRevocation,
    LinkedWithRevocationPending,
    LinkedWithManualRevocation,
}

/// A retired generation eligible for cleanup, irrespective of newer links.
#[derive(Clone)]
pub struct RetiredGeneration {
    generation: AccountGeneration,
    pub(super) retired_at: u64,
}

impl RetiredGeneration {
    pub(super) fn generation(&self) -> &AccountGeneration {
        &self.generation
    }

    /// Only this session may be opened for remote logout.
    pub fn session_file(&self) -> &Path {
        self.generation.session_file()
    }

    /// Whether the local erasure deadline has elapsed.
    pub fn expired_at(&self, now: u64) -> bool {
        now >= self.retired_at.saturating_add(LINK_RETENTION_SECONDS)
    }
}

/// Result of attempting remote logout on a retired session.
pub enum RetirementOutcome {
    LoggedOut,
    ManualRevocation,
}

/// The consent revision and Telegram position at the latest opt-in.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct RecordingStart {
    pub(super) epoch: u64,
    pub(super) pts: i32,
    // Version 0.29 recordings have no known wall-clock opt-in time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) started_at: Option<i64>,
}

/// Owner selection for one active generation.
#[derive(Default)]
pub(super) struct RecordingSettings {
    pub(super) revision: u64,
    pub(super) groups: BTreeMap<String, RecordingStart>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum StoreMode {
    Reader,
    Writer,
    Direct,
}

fn marker_present(root: &Path, name: &str) -> Result<bool, StorageError> {
    match fs::symlink_metadata(root.join(name)) {
        Ok(entry) if entry.is_file() && entry.len() == 0 => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(StorageError::Unavailable),
    }
}

fn persist_marker(root: &Path, name: &str) -> Result<(), StorageError> {
    let unavailable = |_| StorageError::Unavailable;
    let file = tempfile::NamedTempFile::new_in(root).map_err(unavailable)?;
    file.as_file().sync_all().map_err(unavailable)?;
    file.persist_noclobber(root.join(name))
        .map_err(|_| StorageError::Unavailable)?;
    #[cfg(unix)]
    File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(unavailable)?;
    Ok(())
}

impl StoreMode {
    // Run under the root lock, before creating accounts.db or touching old sessions.
    // The marker also protects a partially initialized root or a missing database.
    fn claim_root(self, root: &Path) -> Result<bool, StorageError> {
        if marker_present(root, DIRECT_MARKER)? {
            if self != Self::Direct || !root.join("accounts.db").is_file() {
                return Err(StorageError::Unavailable);
            }
            return Ok(false);
        }
        if self != Self::Direct {
            return Ok(false);
        }
        let unavailable = |_| StorageError::Unavailable;
        for entry in fs::read_dir(root).map_err(unavailable)? {
            if entry.map_err(unavailable)?.file_name() != "service.lock" {
                return Err(StorageError::Unavailable);
            }
        }
        persist_marker(root, DIRECT_MARKER)?;
        Ok(true)
    }
}

/// Private service metadata database and its exclusive data-root lock.
pub struct AccountStore {
    mode: StoreMode,
    pub(super) db: Mutex<Connection>,
    root: PathBuf,
    _lock: File,
}

impl AccountStore {
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Acquire the data-root lock and migrate the account database to schema 4,
    /// including the restricted writer ledger. Older binaries reject this root.
    ///
    /// # Errors
    /// Returns a conflict for an occupied root or fails if storage is insecure or unavailable.
    pub async fn open(root: &Path) -> Result<Self, StorageError> {
        Self::open_config(root, true).await
    }

    // A reader-only deployment can stay on schema 3. Never downgrade an
    // existing writer root when disabling the restricted client policy.
    pub(super) async fn open_config(root: &Path, writer: bool) -> Result<Self, StorageError> {
        let mode = if writer {
            StoreMode::Writer
        } else {
            StoreMode::Reader
        };
        Self::open_mode(root, mode).await
    }

    pub(super) async fn open_direct(root: &Path) -> Result<Self, StorageError> {
        Self::open_mode(root, StoreMode::Direct).await
    }

    async fn open_mode(root: &Path, mode: StoreMode) -> Result<Self, StorageError> {
        let lock_path = prepare_private_database(&root.join("service.lock"))
            .await
            .map_err(|_| StorageError::Unavailable)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|_| StorageError::Unavailable)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => StorageError::RootLocked,
            TryLockError::Error(_) => StorageError::Unavailable,
        })?;
        let root = lock_path
            .parent()
            .ok_or(StorageError::Unavailable)?
            .to_owned();
        let has_join_marker = marker_present(&root, JOIN_MARKER)?;
        if has_join_marker && mode != StoreMode::Direct {
            return Err(StorageError::Unavailable);
        }
        let fresh_direct = mode.claim_root(&root)?;
        let path = prepare_private_database(&root.join("accounts.db"))
            .await
            .map_err(|_| StorageError::Unavailable)?;
        let db = Builder::new_local(path)
            .build()
            .await
            .map_err(db_failure)?
            .connect()
            .map_err(db_failure)?;
        let mut rows = db
            .query("PRAGMA user_version", ())
            .await
            .map_err(db_failure)?;
        let version = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Unavailable)?
            .get::<i64>(0)
            .map_err(db_failure)?;
        drop(rows);
        match (mode, fresh_direct, version) {
            (StoreMode::Direct, true, 0) => {}
            (StoreMode::Direct, false, 5 | 6) if has_join_marker == (version == 6) => {
                super::telegram_auth::store::validate(&db).await?;
            }
            (StoreMode::Reader | StoreMode::Writer, false, 0..=4) => {}
            _ => return Err(StorageError::Unavailable),
        }
        db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;")
            .await
            .map_err(db_failure)?;
        if version == 0 {
            db.execute_batch(SCHEMA).await.map_err(db_failure)?;
        }
        if version < 2 {
            db.execute_batch(
                "BEGIN IMMEDIATE;
                 ALTER TABLE grants ADD COLUMN group_refs TEXT NOT NULL DEFAULT '[]';
                 PRAGMA user_version = 2;
                 COMMIT;",
            )
            .await
            .map_err(db_failure)?;
        }
        if version < 3 {
            db.execute_transactional_batch(
                "ALTER TABLE generations ADD COLUMN recording_revision INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE generations ADD COLUMN recording_groups TEXT NOT NULL DEFAULT '{}';
                 CREATE INDEX recording_accounts ON generations(id)
                     WHERE state = 'active' AND recording_groups != '{}';
                 PRAGMA user_version = 3;",
            )
            .await
            .map_err(db_failure)?;
        }
        if mode != StoreMode::Reader && version < 4 {
            db.execute_transactional_batch(GROUP_SEND_SCHEMA)
                .await
                .map_err(db_failure)?;
        }
        if fresh_direct {
            super::telegram_auth::store::initialize(&db).await?;
        }
        if mode == StoreMode::Direct {
            // Recovery owns the root lock and runs even when joins are disabled.
            // Refuse incomplete evidence before recovering or deleting sessions.
            super::telegram_auth::join_ledger::prepare(&db, version < 6, || {
                persist_marker(&root, JOIN_MARKER)
            })
            .await?;
        }
        let store = Self {
            mode,
            db: Mutex::new(db),
            root,
            _lock: lock,
        };
        store.recover_starting().await?;
        Ok(store)
    }

    /// Reserve a distinct generation and create its private session directory.
    ///
    /// # Errors
    /// Returns a conflict if the principal already has a link or pending attempt.
    pub async fn start(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<AccountGeneration, StorageError> {
        self.reserve(Some((issuer, subject))).await
    }

    pub(super) async fn start_direct(&self) -> Result<AccountGeneration, StorageError> {
        self.reserve(None).await
    }

    pub(super) fn is_direct(&self) -> bool {
        self.mode == StoreMode::Direct
    }

    async fn reserve(
        &self,
        owner: Option<(&str, &str)>,
    ) -> Result<AccountGeneration, StorageError> {
        if self.is_direct() != owner.is_none() {
            return Err(StorageError::Conflict);
        }
        let mut entropy = [0; 16];
        getrandom::fill(&mut entropy).map_err(|_| StorageError::Unavailable)?;
        let id = entropy
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let generation = self.generation(id)?;
        // A pending reservation has only a random internal key, never a Telegram identity.
        let (issuer, subject) =
            owner.unwrap_or((super::telegram_auth::store::PENDING_ISSUER, generation.id()));
        let db = self.db.lock().await;
        let inserted = db.execute(
            "INSERT OR IGNORE INTO generations(id, issuer, subject, state) VALUES (?1, ?2, ?3, 'starting')",
            params![generation.id.as_str(), issuer, subject],
        ).await.map_err(db_failure)?;
        if inserted != 1 {
            return Err(StorageError::Conflict);
        }
        let directory = generation.path.parent().ok_or(StorageError::Unavailable)?;
        if private_dir(directory).is_err() {
            db.execute(
                "DELETE FROM generations WHERE id = ?1",
                [generation.id.as_str()],
            )
            .await
            .map_err(db_failure)?;
            return Err(StorageError::Unavailable);
        }
        Ok(generation)
    }

    /// Activate a generation after Telegram has verified the authorized user.
    ///
    /// # Errors
    /// Returns a conflict if either identity has already been linked.
    pub async fn activate(
        &self,
        generation: &AccountGeneration,
        telegram_id: i64,
    ) -> Result<(), StorageError> {
        if self.is_direct() || telegram_id <= 0 {
            return Err(StorageError::Conflict);
        }
        let db = self.db.lock().await;
        let updated = db
            .execute(
                "UPDATE OR IGNORE generations SET state = 'active', telegram_id = ?2, retired_at = NULL
             WHERE id = ?1 AND state IN ('starting', 'verifying')",
                params![generation.id.as_str(), telegram_id],
            )
            .await
            .map_err(db_failure)?;
        changed(updated)
    }

    /// Load the active generation of an authenticated principal.
    ///
    /// # Errors
    /// Returns a storage failure if the account mapping cannot be read.
    pub async fn active(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<AccountGeneration>, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db.query(
            "SELECT id FROM generations WHERE issuer = ?1 AND subject = ?2 AND state = 'active'",
            params![issuer, subject],
        ).await.map_err(db_failure)?;
        rows.next()
            .await
            .map_err(db_failure)?
            .map(|row| self.generation(row.get::<String>(0).map_err(db_failure)?))
            .transpose()
    }

    /// A narrowed deployment ceiling ends consent for removed groups. A later
    /// widening must sample new Telegram positions before recording can resume.
    pub(super) async fn restrict_recordings(
        &self,
        groups: &std::collections::HashSet<String>,
    ) -> Result<(), StorageError> {
        let allowed = serde_json::to_string(groups).map_err(|_| StorageError::Unavailable)?;
        self.db.lock().await.execute(
            "UPDATE generations SET recording_revision = recording_revision + 1,
                recording_groups = (SELECT json_group_object(key, json(value)) FROM json_each(generations.recording_groups)
                                    WHERE key IN (SELECT value FROM json_each(?1)))
             WHERE state = 'active' AND recording_groups != '{}'
               AND EXISTS (SELECT 1 FROM json_each(generations.recording_groups)
                           WHERE key NOT IN (SELECT value FROM json_each(?1)))",
            [allowed],
        ).await.map_err(db_failure)?;
        Ok(())
    }

    pub(super) async fn recording_accounts(
        &self,
        after: &str,
    ) -> Result<Vec<(AccountGeneration, String, String)>, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT id, issuer, subject FROM generations
                 WHERE state = 'active' AND recording_groups != '{}' AND id > ?1 ORDER BY id LIMIT 16",
                [after],
            )
            .await
            .map_err(db_failure)?;
        let mut accounts = Vec::new();
        while let Some(row) = rows.next().await.map_err(db_failure)? {
            accounts.push((
                self.generation(row.get::<String>(0).map_err(db_failure)?)?,
                row.get::<String>(1).map_err(db_failure)?,
                row.get::<String>(2).map_err(db_failure)?,
            ));
        }
        Ok(accounts)
    }

    pub(super) async fn recordings(
        &self,
        generation: &AccountGeneration,
    ) -> Result<RecordingSettings, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db.query(
            "SELECT recording_revision, recording_groups FROM generations WHERE id = ?1 AND state = 'active'",
            [generation.id()],
        ).await.map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Missing)?;
        let groups = serde_json::from_str(&row.get::<String>(1).map_err(db_failure)?)
            .map_err(|_| StorageError::Unavailable)?;
        Ok(RecordingSettings {
            revision: row.get(0).map_err(db_failure)?,
            groups,
        })
    }

    pub(super) async fn save_recordings(
        &self,
        generation: &AccountGeneration,
        previous: u64,
        settings: &RecordingSettings,
    ) -> Result<(), StorageError> {
        let encoded =
            serde_json::to_string(&settings.groups).map_err(|_| StorageError::Unavailable)?;
        let db = self.db.lock().await;
        let count = db
            .execute(
                "UPDATE generations SET recording_revision = ?3, recording_groups = ?4
             WHERE id = ?1 AND state = 'active' AND recording_revision = ?2",
                params![
                    generation.id(),
                    integer(previous)?,
                    integer(settings.revision)?,
                    encoded
                ],
            )
            .await
            .map_err(db_failure)?;
        changed(count)
    }

    pub(super) async fn is_active_generation(
        &self,
        generation: &AccountGeneration,
    ) -> Result<bool, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT 1 FROM generations WHERE id = ?1 AND state = 'active'",
                [generation.id()],
            )
            .await
            .map_err(db_failure)?;
        Ok(rows.next().await.map_err(db_failure)?.is_some())
    }

    /// Durably disable the active generation before its session is touched.
    ///
    /// # Errors
    /// Returns a storage error if local retirement cannot be committed.
    pub async fn retire(
        &self,
        issuer: &str,
        subject: &str,
        now: u64,
    ) -> Result<Option<AccountGeneration>, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "UPDATE generations SET state = 'pending', retired_at = ?3, telegram_id = NULL, recording_groups = '{}'
             WHERE issuer = ?1 AND subject = ?2 AND state = 'active' RETURNING id",
                params![issuer, subject, integer(now)?],
            )
            .await
            .map_err(db_failure)?;
        let retired = rows
            .next()
            .await
            .map_err(db_failure)?
            .map(|row| self.generation(row.get::<String>(0).map_err(db_failure)?))
            .transpose()?;
        // Finish the statement so the RETURNING mutation is durably committed.
        if rows.next().await.map_err(db_failure)?.is_some() {
            return Err(StorageError::Unavailable);
        }
        Ok(retired)
    }

    /// List retired generations in bounded cleanup batches.
    ///
    /// # Errors
    /// Returns a storage failure if cleanup metadata cannot be read.
    pub async fn pending_retirements(&self) -> Result<Vec<RetiredGeneration>, StorageError> {
        self.retirements_after(None, None).await
    }

    pub(super) async fn retirements_after(
        &self,
        after: Option<&RetiredGeneration>,
        due: Option<u64>,
    ) -> Result<Vec<RetiredGeneration>, StorageError> {
        let db = self.db.lock().await;
        let cursor = after.map_or("", |item| item.generation.id.as_str());
        let mut rows = if self.is_direct() && let Some(now) = due {
            db.query(
                "SELECT id, retired_at FROM generations
                 WHERE state='pending' AND id>?1 AND next_logout<=?2 ORDER BY id LIMIT 64",
                params![cursor, integer(now)?],
            ).await
        } else {
            db.query(
                "SELECT id, retired_at FROM generations WHERE state = 'pending' AND id > ?1 ORDER BY id LIMIT 64",
                [cursor],
            ).await
        }.map_err(db_failure)?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next().await.map_err(db_failure)? {
            pending.push(RetiredGeneration {
                generation: self.generation(row.get::<String>(0).map_err(db_failure)?)?,
                retired_at: row.get::<u64>(1).map_err(db_failure)?,
            });
        }
        Ok(pending)
    }

    /// Purge the retired files and preserve their safe remote-revocation status.
    ///
    /// # Errors
    /// Returns a storage failure if purging or committing the status fails.
    pub async fn finish_retirement(
        &self,
        retired: &RetiredGeneration,
        outcome: RetirementOutcome,
    ) -> Result<(), StorageError> {
        let db = self.db.lock().await;
        let id = retired.generation.id.as_str();
        let mut rows = db
            .query(
                "SELECT issuer FROM generations WHERE id = ?1 AND state = 'pending'",
                [id],
            )
            .await
            .map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Missing)?;
        let unowned = self.is_direct()
            && row.get::<String>(0).map_err(db_failure)?
                == super::telegram_auth::store::PENDING_ISSUER;
        drop(rows);
        // Preserve the disposition before erasure so a restart can finish the purge
        // without treating a successfully logged-out session as unconfirmed.
        let state = match outcome {
            RetirementOutcome::LoggedOut => "logged_out",
            RetirementOutcome::ManualRevocation => "manual",
        };
        db.execute(
            "UPDATE generations SET state = ?2 WHERE id = ?1",
            params![id, state],
        )
        .await
        .map_err(db_failure)?;
        remove_generation(&self.generation(id.to_owned())?)?;
        db.execute("DELETE FROM grants WHERE generation = ?1", [id])
            .await
            .map_err(db_failure)?;
        if unowned || matches!(outcome, RetirementOutcome::LoggedOut) {
            db.execute("DELETE FROM generations WHERE id = ?1", [id])
                .await
                .map_err(db_failure)?;
        }
        Ok(())
    }

    /// Get a non-secret account state for the authenticated principal.
    ///
    /// # Errors
    /// Returns a storage failure if the local state cannot be read.
    pub async fn status(&self, issuer: &str, subject: &str) -> Result<LinkState, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT coalesce(max(state = 'active'), 0), coalesce(max(state IN ('starting', 'verifying')), 0),
                 coalesce(max(state = 'pending'), 0), coalesce(max(state = 'manual'), 0)
             FROM generations WHERE issuer = ?1 AND subject = ?2",
                params![issuer, subject],
            )
            .await
            .map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Unavailable)?;
        let active = row.get::<i64>(0).map_err(db_failure)? != 0;
        let starting = row.get::<i64>(1).map_err(db_failure)? != 0;
        let pending = row.get::<i64>(2).map_err(db_failure)? != 0;
        let manual = row.get::<i64>(3).map_err(db_failure)? != 0;
        Ok(match (active, pending, manual, starting) {
            (true, true, _, _) => LinkState::LinkedWithRevocationPending,
            (true, false, true, _) => LinkState::LinkedWithManualRevocation,
            (true, false, false, _) => LinkState::Linked,
            (false, true, _, _) => LinkState::RevocationPending,
            (false, false, true, _) => LinkState::ManualRevocation,
            (false, false, false, true) => LinkState::Linking,
            (false, false, false, false) => LinkState::Unlinked,
        })
    }

    /// Fetch the client grant, including the initial empty revision.
    ///
    /// # Errors
    /// Fails if the generation is no longer active or storage is unavailable.
    pub async fn grant(
        &self,
        generation: &AccountGeneration,
        client: &str,
    ) -> Result<GrantSnapshot, StorageError> {
        let db = self.db.lock().await;
        let mut rows = db.query(
            "SELECT grants.revision, grants.read_scope, grants.send_enabled, grants.group_refs
             FROM generations LEFT JOIN grants ON grants.generation = generations.id AND grants.client = ?2
             WHERE generations.id = ?1 AND generations.state = 'active'",
            params![generation.id.as_str(), client],
        ).await.map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Missing)?;
        let Some(revision) = row.get::<Option<u64>>(0).map_err(db_failure)? else {
            return Ok(GrantSnapshot::default());
        };
        let read = serde_json::from_str(&row.get::<String>(1).map_err(db_failure)?)
            .map_err(|_| StorageError::Unavailable)?;
        let group_refs = serde_json::from_str(&row.get::<String>(3).map_err(db_failure)?)
            .map_err(|_| StorageError::Unavailable)?;
        Ok(GrantSnapshot {
            group_refs,
            revision,
            read,
            send_enabled: row.get::<i64>(2).map_err(db_failure)? != 0,
        })
    }

    /// Compare-and-swap a client grant on a still-active generation.
    ///
    /// # Errors
    /// Returns a conflict for a stale revision or retired generation, or an invalid grant.
    pub async fn update_grant(
        &self,
        generation: &AccountGeneration,
        client: &str,
        update: GrantUpdate,
    ) -> Result<GrantSnapshot, StorageError> {
        self.update_grant_with_groups(generation, client, update, None)
            .await
    }

    pub(super) async fn update_grant_with_groups(
        &self,
        generation: &AccountGeneration,
        client: &str,
        update: GrantUpdate,
        group_refs: Option<Vec<String>>,
    ) -> Result<GrantSnapshot, StorageError> {
        let read = normalize_grant(update.read)?;
        let group_refs = group_refs.map(normalize_group_grant).transpose()?;
        let groups = group_refs
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| StorageError::InvalidGrant)?;
        let revision = update
            .expected_revision
            .checked_add(1)
            .ok_or(StorageError::InvalidGrant)?;
        let encoded = serde_json::to_string(&read).map_err(|_| StorageError::InvalidGrant)?;
        let db = self.db.lock().await;
        let mut rows = db.query(
            "INSERT INTO grants(generation, client, revision, read_scope, send_enabled, group_refs)
             SELECT ?1, ?2, ?3, ?4, ?5, coalesce(?7, '[]') WHERE EXISTS
                 (SELECT 1 FROM generations WHERE id = ?1 AND state = 'active')
                 AND coalesce((SELECT revision FROM grants WHERE generation = ?1 AND client = ?2), 0) = ?6
             ON CONFLICT(generation, client) DO UPDATE SET
                 revision = excluded.revision, read_scope = excluded.read_scope,
                 send_enabled = excluded.send_enabled, group_refs = coalesce(?7, grants.group_refs)
             RETURNING group_refs",
            params![generation.id.as_str(), client, integer(revision)?, encoded, i64::from(update.send_enabled), integer(update.expected_revision)?, groups],
        ).await.map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Conflict)?;
        let group_refs = serde_json::from_str(&row.get::<String>(0).map_err(db_failure)?)
            .map_err(|_| StorageError::Unavailable)?;
        while rows.next().await.map_err(db_failure)?.is_some() {}
        Ok(GrantSnapshot {
            group_refs,
            revision,
            read,
            send_enabled: update.send_enabled,
        })
    }

    pub(super) async fn begin_verification(
        &self,
        generation: &AccountGeneration,
        now: u64,
    ) -> Result<(), StorageError> {
        let updated = self.db.lock().await.execute(
            "UPDATE generations SET state = 'verifying', retired_at = ?2 WHERE id = ?1 AND state = 'starting'",
            params![generation.id.as_str(), integer(now)?],
        ).await.map_err(db_failure)?;
        changed(updated)
    }

    pub(super) async fn await_password(
        &self,
        generation: &AccountGeneration,
    ) -> Result<(), StorageError> {
        // A direct QR may already have been accepted. Never downgrade the logout intent.
        if self.is_direct() {
            return Err(StorageError::Conflict);
        }
        let updated = self.db.lock().await.execute(
            "UPDATE generations SET state = 'starting', retired_at = NULL WHERE id = ?1 AND state = 'verifying'",
            [generation.id.as_str()],
        ).await.map_err(db_failure)?;
        changed(updated)
    }

    pub(super) async fn retire_starting(
        &self,
        generation: &AccountGeneration,
        now: u64,
    ) -> Result<(), StorageError> {
        self.db
            .lock()
            .await
            .execute(
                "UPDATE generations SET state = 'pending', retired_at = coalesce(retired_at, ?2)
             WHERE id = ?1 AND state IN ('starting', 'verifying')",
                params![generation.id.as_str(), integer(now)?],
            )
            .await
            .map_err(db_failure)?;
        Ok(())
    }

    pub(super) async fn abandon(&self, generation: &AccountGeneration) -> Result<(), StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT 1 FROM generations WHERE id = ?1 AND state = 'starting'",
                [generation.id.as_str()],
            )
            .await
            .map_err(db_failure)?;
        if rows.next().await.map_err(db_failure)?.is_none() {
            return Ok(());
        }
        drop(rows);
        remove_generation(generation)?;
        db.execute(
            "DELETE FROM generations WHERE id = ?1 AND state = 'starting'",
            [generation.id.as_str()],
        )
        .await
        .map_err(db_failure)?;
        Ok(())
    }

    pub(super) async fn replace_eligible_channels(
        &self,
        channels: Option<&std::collections::HashSet<String>>,
    ) -> Result<(), StorageError> {
        let db = self.db.lock().await;
        let transaction = db.transaction().await.map_err(db_failure)?;
        transaction
            .execute("DELETE FROM eligible_content", ())
            .await
            .map_err(db_failure)?;
        for channel in channels.into_iter().flatten() {
            transaction
                .execute(
                    "INSERT INTO eligible_content VALUES (?1)",
                    [channel.as_str()],
                )
                .await
                .map_err(db_failure)?;
        }
        transaction.commit().await.map_err(db_failure)
    }

    async fn recover_starting(&self) -> Result<(), StorageError> {
        let db = self.db.lock().await;
        // The process may have died after Telegram accepted a code/password.
        // Preserve the only material that can log out that old session.
        db.execute(
            "UPDATE generations SET state = 'pending' WHERE state = 'verifying'",
            (),
        )
        .await
        .map_err(db_failure)?;
        let mut rows = db
            .query(
                "SELECT id FROM generations WHERE state IN ('starting', 'logged_out', 'manual')",
                (),
            )
            .await
            .map_err(db_failure)?;
        while let Some(row) = rows.next().await.map_err(db_failure)? {
            let generation = self.generation(row.get::<String>(0).map_err(db_failure)?)?;
            remove_generation(&generation)?;
        }
        drop(rows);
        db.execute_batch(
            "DELETE FROM grants WHERE generation IN (SELECT id FROM generations WHERE state IN ('logged_out', 'manual'));
             DELETE FROM generations WHERE state IN ('starting', 'logged_out');",
        ).await.map_err(db_failure)?;
        if self.is_direct() {
            // Recovery finished erasing files above. There is no owner for this warning.
            db.execute(
                "DELETE FROM generations WHERE state='manual' AND issuer=?1",
                [super::telegram_auth::store::PENDING_ISSUER],
            )
            .await
            .map_err(db_failure)?;
        }
        Ok(())
    }

    pub(super) fn generation(&self, id: String) -> Result<AccountGeneration, StorageError> {
        if id.len() != 32
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(StorageError::Unavailable);
        }
        let path = self.root.join(&id).join(SESSION_FILE);
        Ok(AccountGeneration { id, path })
    }
}

fn normalize_grant(read: ReadGrant) -> Result<ReadGrant, StorageError> {
    let ReadGrant::Channels(mut channels) = read else {
        return Ok(read);
    };
    if channels.len() > 1_000
        || channels.iter().any(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .is_none_or(|id| id.to_string() != *value)
        })
    {
        return Err(StorageError::InvalidGrant);
    }
    channels.sort_unstable();
    channels.dedup();
    Ok(ReadGrant::Channels(channels))
}

fn normalize_group_grant(mut groups: Vec<String>) -> Result<Vec<String>, StorageError> {
    if groups.len() > 1_000
        || groups
            .iter()
            .any(|group| group.parse::<GroupRef>().is_err())
    {
        return Err(StorageError::InvalidGrant);
    }
    groups.sort_unstable();
    groups.dedup();
    Ok(groups)
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn remove_generation(generation: &AccountGeneration) -> Result<(), StorageError> {
    let directory = generation.path.parent().ok_or(StorageError::Unavailable)?;
    match fs::remove_dir_all(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(StorageError::Unavailable),
    }
}

pub(super) fn db_failure(_: libsql::Error) -> StorageError {
    StorageError::Unavailable
}

pub(super) fn integer(value: u64) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|_| StorageError::InvalidGrant)
}

pub(super) fn changed(count: u64) -> Result<(), StorageError> {
    if count == 1 {
        Ok(())
    } else {
        Err(StorageError::Conflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn group_send_migration_preserves_v3_without_inheriting_broad_send() {
        let root = tempfile::tempdir().expect("private root");
        let store = AccountStore::open_config(root.path(), false)
            .await
            .expect("reader");
        let db = store.db.lock().await;
        let mut rows = db.query("PRAGMA user_version", ()).await.expect("version");
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            3
        );
        drop(rows);
        drop(db);
        let account = store.start("issuer", "owner").await.expect("start");
        store.activate(&account, 101).await.expect("activate");
        let grant = store
            .update_grant_with_groups(
                &account,
                "client",
                GrantUpdate {
                    expected_revision: 0,
                    read: ReadGrant::Channels(vec!["42".into()]),
                    send_enabled: true,
                },
                Some(vec!["supergroup:42".into()]),
            )
            .await
            .expect("broad grant");
        store
            .db
            .lock()
            .await
            .execute_batch(
                r#"UPDATE generations SET recording_revision=3,
                   recording_groups='{"supergroup:42":{"epoch":2,"pts":321}}';"#,
            )
            .await
            .expect("prepare v3 database");
        drop(store);

        let store = AccountStore::open_config(root.path(), true)
            .await
            .expect("migrate");
        assert_eq!(
            store.grant(&account, "client").await.expect("preserved"),
            grant
        );
        let settings = store.recordings(&account).await.expect("recordings");
        assert_eq!(settings.revision, 3);
        assert_eq!(settings.groups["supergroup:42"].pts, 321);
        let db = store.db.lock().await;
        let mut rows = db.query("PRAGMA user_version", ()).await.expect("version");
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            4
        );
        drop(rows);
        let mut rows = db.query(
            "SELECT count(*) FROM group_send_grants UNION ALL SELECT count(*) FROM group_send_operations",
            (),
        ).await.expect("new tables");
        for _ in 0..2 {
            assert_eq!(
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
                0
            );
        }
        drop(rows);
        db.execute_batch("PRAGMA user_version=5;")
            .await
            .expect("future schema");
        drop(db);
        drop(store);
        assert!(matches!(
            AccountStore::open(root.path()).await,
            Err(StorageError::Unavailable)
        ));
    }

    #[tokio::test]
    async fn interrupted_verification_is_quarantined_on_restart() {
        let root = tempfile::tempdir().expect("root");
        let store = AccountStore::open(root.path()).await.expect("open");
        let old = store
            .start("issuer", "owner")
            .await
            .expect("start verification");
        store
            .begin_verification(&old, 1)
            .await
            .expect("intent committed");
        std::fs::write(old.session_file(), b"fixture authorization").expect("session");
        drop(store);
        let store = AccountStore::open(root.path()).await.expect("restart");
        assert_eq!(
            store.status("issuer", "owner").await.expect("status"),
            LinkState::RevocationPending
        );
        let pending = store.pending_retirements().await.expect("quarantine");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].session_file(), old.session_file());
        assert!(pending[0].expired_at(86_401));
        assert!(old.session_file().exists());
        let new = store.start("issuer", "owner").await.expect("fresh attempt");
        store.activate(&new, 123).await.expect("new link");
        store
            .finish_retirement(&pending[0], RetirementOutcome::ManualRevocation)
            .await
            .expect("purge");
        assert!(!old.session_file().exists());
        assert!(
            store
                .active("issuer", "owner")
                .await
                .expect("mapping")
                .as_ref()
                == Some(&new)
        );
    }
}

#[cfg(test)]
mod group_grant_tests {
    use super::{
        AccountStore, GrantUpdate, ReadGrant, RecordingSettings, RecordingStart, StorageError,
    };

    #[tokio::test]
    async fn legacy_recording_keeps_its_consent_and_unknown_start_time() {
        let root = tempfile::tempdir().unwrap();
        let store = AccountStore::open(root.path()).await.unwrap();
        let account = store.start("issuer", "owner").await.unwrap();
        store.activate(&account, 1).await.unwrap();
        store
            .db
            .lock()
            .await
            .execute(
                "UPDATE generations SET recording_revision=3, recording_groups=?2 WHERE id=?1",
                [account.id(), r#"{"chat:7":{"epoch":2,"pts":321}}"#],
            )
            .await
            .unwrap();
        drop(store);
        let store = AccountStore::open(root.path()).await.unwrap();
        let mut settings = store.recordings(&account).await.unwrap();
        assert_eq!(settings.revision, 3);
        assert_eq!(
            settings.groups["chat:7"],
            RecordingStart {
                epoch: 2,
                pts: 321,
                started_at: None
            }
        );
        settings.revision += 1;
        settings.groups.insert(
            "chat:8".into(),
            RecordingStart {
                epoch: 4,
                pts: 322,
                started_at: Some(1_700_000_000),
            },
        );
        store.save_recordings(&account, 3, &settings).await.unwrap();
        assert_eq!(
            store.recordings(&account).await.unwrap().groups,
            settings.groups
        );
    }

    #[tokio::test]
    async fn recording_metadata_survives_restart_and_sweeps_only_selected_accounts() {
        let root = tempfile::tempdir().expect("private root");
        let store = AccountStore::open(root.path()).await.unwrap();
        let first = store.start("issuer", "one").await.unwrap();
        let other = store.start("issuer", "two").await.unwrap();
        store.activate(&first, 1).await.unwrap();
        store.activate(&other, 2).await.unwrap();
        assert!(store.recording_accounts("").await.unwrap().is_empty());
        let settings = RecordingSettings {
            revision: 1,
            groups: [(
                "chat:2".to_string(),
                RecordingStart {
                    epoch: 1,
                    pts: 100,
                    started_at: Some(1_700_000_000),
                },
            )]
            .into(),
        };
        store.save_recordings(&first, 0, &settings).await.unwrap();
        assert!(matches!(
            store.save_recordings(&first, 0, &settings).await,
            Err(StorageError::Conflict)
        ));
        drop(store);
        let store = AccountStore::open(root.path()).await.unwrap();
        let selected = store.recordings(&first).await.unwrap();
        assert_eq!(selected.revision, 1);
        assert_eq!(selected.groups, settings.groups);
        let accounts = store.recording_accounts("").await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].0.id(), first.id());
        assert!(store.recordings(&other).await.unwrap().groups.is_empty());
        store
            .restrict_recordings(&["chat:2".to_owned()].into())
            .await
            .unwrap();
        assert_eq!(store.recordings(&first).await.unwrap().revision, 1);
        store
            .restrict_recordings(&Default::default())
            .await
            .unwrap();
        let narrowed = store.recordings(&first).await.unwrap();
        assert_eq!(narrowed.revision, 2);
        assert!(narrowed.groups.is_empty());
        assert!(store.recording_accounts("").await.unwrap().is_empty());
        store.retire("issuer", "one", 1).await.unwrap();
        assert!(store.recording_accounts("").await.unwrap().is_empty());
        let replacement = store.start("issuer", "one").await.unwrap();
        store.activate(&replacement, 1).await.unwrap();
        assert!(
            store
                .recordings(&replacement)
                .await
                .unwrap()
                .groups
                .is_empty()
        );
    }

    #[tokio::test]
    async fn explicit_group_grant_is_revisioned_and_preserved_by_legacy_updates() {
        let root = tempfile::tempdir().expect("private root");
        let store = AccountStore::open(root.path())
            .await
            .expect("account store");
        let account = store
            .start("issuer", "owner")
            .await
            .expect("reserve account");
        store
            .begin_verification(&account, 0)
            .await
            .expect("begin verification");
        store
            .activate(&account, 777)
            .await
            .expect("activate account");
        let update = |expected_revision| GrantUpdate {
            expected_revision,
            read: ReadGrant::Channels(vec!["42".into()]),
            send_enabled: false,
        };
        let first = store
            .update_grant_with_groups(
                &account,
                "client",
                update(0),
                Some(vec![
                    "supergroup:42".into(),
                    "chat:42".into(),
                    "chat:42".into(),
                ]),
            )
            .await
            .expect("group grant");
        assert_eq!(first.group_refs, ["chat:42", "supergroup:42"]);
        assert!(
            store
                .update_grant_with_groups(&account, "client", update(0), Some(vec![]))
                .await
                .is_err()
        );
        assert!(
            store
                .update_grant_with_groups(
                    &account,
                    "client",
                    update(1),
                    Some(vec!["chat:042".into()])
                )
                .await
                .is_err()
        );
        let second = store
            .update_grant(&account, "client", update(1))
            .await
            .expect("legacy update");
        assert_eq!(second.group_refs, first.group_refs);
        let revoked = store
            .update_grant_with_groups(&account, "client", update(2), Some(vec![]))
            .await
            .expect("revoke groups");
        assert!(revoked.group_refs.is_empty());
        assert_eq!(
            store
                .grant(&account, "client")
                .await
                .expect("current grant"),
            revoked
        );
    }
}

#[cfg(test)]
mod direct_tests;
