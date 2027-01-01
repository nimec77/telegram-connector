//! Schema 6. Each operation and its ordered per-target evidence are a
//! single bounded row. No generation foreign key, since unlinking must never
//! erase a possible dispatch or an account-wide flood wait.

use super::{ApiError, Entry, Spec, conflict, invalid, missing};
use crate::service::storage::{StorageError, db_failure, integer};
use libsql::{Connection, Transaction, TransactionBehavior, params};
use sha2::{Digest as _, Sha256};

const OWNER_LIMIT: usize = 128;
const ROOT_LIMIT: i64 = 10_000;

const SCHEMA: &[&str] = &[
    "CREATE TABLE join_meta (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        clock_floor INTEGER NOT NULL CHECK(clock_floor>=0),
        operations INTEGER NOT NULL CHECK(operations>=0),
        cooldowns INTEGER NOT NULL CHECK(cooldowns>=0)
    ) STRICT",
    "CREATE TABLE join_operations (
        operation_id TEXT PRIMARY KEY,
        subject TEXT NOT NULL,
        retain_until INTEGER,
        evidence TEXT NOT NULL CHECK(length(evidence) BETWEEN 1 AND 8192),
        checksum BLOB NOT NULL CHECK(length(checksum)=32)
    ) STRICT",
    "CREATE INDEX join_owner ON join_operations(subject)",
    "CREATE INDEX join_expiry ON join_operations(retain_until)",
    "CREATE TABLE join_cooldowns (
        subject TEXT PRIMARY KEY,
        until_time INTEGER NOT NULL CHECK(until_time>0)
    ) STRICT",
];

// Before session-file cleanup reject missing writer evidence, dangling foreign
// keys, altered join tables or a partial downgrade. Old direct roots may predate
// native_login, which is an additive table created by tokens::recover.
async fn validate(db: &Connection) -> Result<(), StorageError> {
    let mut rows = db
        .query(
            "SELECT 1 WHERE
            (SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN
               ('generations','grants','eligible_content','group_send_grants',
                'group_send_meta','group_send_operations','native_writers','native_spent'))=8
            AND (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN
               ('native_unlink','native_rotation','native_consent_changed'))=3
            AND (SELECT count(*) FROM pragma_table_info('group_send_operations')
                 WHERE name IN ('issuer','subject','client','operation_id','generation',
                   'group_ref','fingerprint','reserved_at','state','outcome','expires_at'))=11
            AND (NOT EXISTS(SELECT 1 FROM group_send_operations)
                 OR EXISTS(SELECT 1 FROM group_send_meta WHERE singleton=1
                           AND length(key_check)=32 AND clock_floor>0))
            AND NOT EXISTS(SELECT 1 FROM pragma_foreign_key_check)
            AND (SELECT quick_check FROM pragma_quick_check)='ok'
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema
                           WHERE tbl_name GLOB 'join_*' AND type='trigger')",
            (),
        )
        .await
        .map_err(db_failure)?;
    if rows.next().await.map_err(db_failure)?.is_none() {
        return Err(StorageError::Unavailable);
    }
    for sql in SCHEMA {
        let mut rows = db
            .query("SELECT 1 FROM sqlite_schema WHERE sql=?1", [*sql])
            .await
            .map_err(db_failure)?;
        if rows.next().await.map_err(db_failure)?.is_none() {
            return Err(StorageError::Unavailable);
        }
    }
    Ok(())
}

pub(in crate::service) async fn prepare(
    db: &Connection,
    migrate: bool,
    persist_marker: impl FnOnce() -> Result<(), StorageError>,
) -> Result<(), StorageError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .await
        .map_err(db_failure)?;
    if migrate {
        // Never IF NOT EXISTS. A v5 database containing join state is not
        // a clean migration source, even if every object looks compatible.
        for sql in SCHEMA {
            tx.execute(sql, ()).await.map_err(db_failure)?;
        }
        tx.execute("INSERT INTO join_meta VALUES (1,0,0,0)", ())
            .await
            .map_err(db_failure)?;
        tx.execute("PRAGMA user_version=6", ())
            .await
            .map_err(db_failure)?;
    }
    validate(&tx).await?;
    let now = advance_clock(&tx).await?;
    let mut rows = tx
        .query(
            "SELECT o.*, c.until_time FROM join_operations o
             LEFT JOIN join_cooldowns c ON c.subject=o.subject",
            (),
        )
        .await
        .map_err(db_failure)?;
    let mut changed = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_failure)? {
        let wait = row.get::<Option<i64>>(5).map_err(db_failure)?;
        let mut entry = decode(row)?;
        if entry.retain_until.is_some_and(|until| until <= now) {
            continue;
        }
        let extended = wait.is_some_and(|until| entry.extend_wait(until as u64));
        if entry.settle(now, true) || extended {
            changed.push(entry);
        }
    }
    drop(rows);
    for entry in changed {
        save(&tx, &entry).await?;
    }
    prune(&tx, now).await?;
    if migrate {
        // Claim the root before commit. Interruption here leaves a v5/marker
        // mismatch, never a clean v5 upgrade with missing dispatch evidence.
        persist_marker()?;
    }
    commit(tx).await
}

async fn advance_clock(db: &Connection) -> Result<u64, StorageError> {
    let now = crate::identity::unix_now().map_err(|_| StorageError::Unavailable)?;
    let updated = db
        .execute(
            "UPDATE join_meta SET clock_floor=?1
         WHERE singleton=1 AND clock_floor<=?1
           AND operations=(SELECT count(*) FROM join_operations)
           AND cooldowns=(SELECT count(*) FROM join_cooldowns)
           AND operations<=?2",
            params![integer(now)?, ROOT_LIMIT],
        )
        .await
        .map_err(db_failure)?;
    if updated != 1 || now == 0 || now > i64::MAX as u64 - super::VALIDITY - super::RETENTION {
        return Err(StorageError::Unavailable);
    }
    Ok(now)
}

// The caller holds the SQLite connection lock until commit. A dropped
// transaction rolls back, even if the awaiting HTTP handler was cancelled.
pub(super) async fn begin(db: &Connection) -> Result<(Transaction, u64), StorageError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .await
        .map_err(db_failure)?;
    let now = advance_clock(&tx).await?;
    Ok((tx, now))
}

pub(super) async fn commit(tx: Transaction) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE join_meta SET operations=(SELECT count(*) FROM join_operations),
                              cooldowns=(SELECT count(*) FROM join_cooldowns)",
        (),
    )
    .await
    .map_err(db_failure)?;
    tx.commit().await.map_err(db_failure)
}

async fn prune(db: &Connection, now: u64) -> Result<(), StorageError> {
    db.execute(
        "DELETE FROM join_operations WHERE retain_until<=?1",
        [integer(now)?],
    )
    .await
    .map_err(db_failure)?;
    db.execute(
        "DELETE FROM join_cooldowns WHERE until_time<=?1",
        [integer(now)?],
    )
    .await
    .map_err(db_failure)?;
    Ok(())
}

// Detect incomplete restores, including a changed retention deadline or
// mismatched owner index. The checksum is for corruption detection only.
fn decode(row: libsql::Row) -> Result<Entry, StorageError> {
    let id: String = row.get(0).map_err(db_failure)?;
    let subject: String = row.get(1).map_err(db_failure)?;
    let retain_until: Option<i64> = row.get(2).map_err(db_failure)?;
    let raw: String = row.get(3).map_err(db_failure)?;
    let checksum: Vec<u8> = row.get(4).map_err(db_failure)?;
    let entry: Entry = serde_json::from_str(&raw).map_err(|_| StorageError::Unavailable)?;
    if checksum != Sha256::digest(raw.as_bytes()).as_slice()
        || entry.spec.operation_id != id
        || entry.spec.subject != subject
        || entry.retain_until.map(integer).transpose()? != retain_until
        || !entry.valid()
    {
        return Err(StorageError::Unavailable);
    }
    Ok(entry)
}

pub(super) async fn save(db: &Connection, entry: &Entry) -> Result<(), StorageError> {
    if !entry.valid() {
        return Err(StorageError::Unavailable);
    }
    let raw = serde_json::to_string(entry).map_err(|_| StorageError::Unavailable)?;
    let checksum = Sha256::digest(raw.as_bytes()).to_vec();
    db.execute(
        "INSERT INTO join_operations(operation_id,subject,retain_until,evidence,checksum)
         VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(operation_id) DO UPDATE SET retain_until=excluded.retain_until,
            evidence=excluded.evidence,checksum=excluded.checksum",
        params![
            entry.spec.operation_id.as_str(),
            entry.spec.subject.as_str(),
            entry.retain_until.map(integer).transpose()?,
            raw,
            checksum
        ],
    )
    .await
    .map_err(db_failure)?;
    Ok(())
}

pub(super) async fn lookup(db: &Connection, spec: &Spec, now: u64) -> Result<Entry, ApiError> {
    let mut rows = db
        .query(
            "SELECT * FROM join_operations WHERE operation_id=?1 AND subject=?2
         AND (retain_until IS NULL OR retain_until>?3)",
            params![
                spec.operation_id.as_str(),
                spec.subject.as_str(),
                integer(now)?
            ],
        )
        .await
        .map_err(db_failure)?;
    let entry = decode(rows.next().await.map_err(db_failure)?.ok_or_else(missing)?)?;
    if !entry.spec.matches(spec) {
        return Err(missing());
    }
    Ok(entry)
}

pub(super) async fn admit(db: &Connection, spec: &Spec, now: u64) -> Result<(), ApiError> {
    prune(db, now).await?;
    let mut rows = db
        .query(
            "SELECT 1 FROM join_operations WHERE operation_id=?1",
            [spec.operation_id.as_str()],
        )
        .await
        .map_err(db_failure)?;
    if rows.next().await.map_err(db_failure)?.is_some() {
        return Err(conflict());
    }
    if !spec.fresh(now) {
        return Err(invalid());
    }
    check_wait(db, &spec.subject, now).await?;
    let mut rows = db
        .query(
            "SELECT * FROM join_operations WHERE subject=?1",
            [spec.subject.as_str()],
        )
        .await
        .map_err(db_failure)?;
    let mut count = 0;
    let mut changed = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_failure)? {
        let mut entry = decode(row)?;
        count += 1;
        if entry.settle(now, false) {
            changed.push(entry);
        } else if entry.overlaps(spec) {
            return Err(conflict());
        }
    }
    drop(rows);
    for entry in changed {
        if entry.overlaps(spec) {
            return Err(conflict());
        }
        save(db, &entry).await?;
    }
    let mut full = db
        .query(
            "SELECT 1 WHERE (SELECT count(*) FROM join_operations)>=?1",
            [ROOT_LIMIT],
        )
        .await
        .map_err(db_failure)?;
    if count >= OWNER_LIMIT || full.next().await.map_err(db_failure)?.is_some() {
        return Err(ApiError::rate_limited(60));
    }
    Ok(())
}

pub(super) async fn check_wait(db: &Connection, subject: &str, now: u64) -> Result<(), ApiError> {
    let mut rows = db
        .query(
            "SELECT until_time-?1 FROM join_cooldowns WHERE subject=?2 AND until_time>?1",
            params![integer(now)?, subject],
        )
        .await
        .map_err(db_failure)?;
    if let Some(row) = rows.next().await.map_err(db_failure)? {
        return Err(ApiError::rate_limited(
            row.get::<i64>(0).map_err(db_failure)? as u64,
        ));
    }
    Ok(())
}

pub(super) async fn set_wait(
    db: &Connection,
    subject: &str,
    now: u64,
    seconds: u64,
) -> Result<(), StorageError> {
    let until = now.saturating_add(seconds.max(1)).min(i64::MAX as u64);
    db.execute(
        "INSERT INTO join_cooldowns VALUES(?1,?2) ON CONFLICT(subject)
         DO UPDATE SET until_time=max(until_time,excluded.until_time)",
        params![subject, integer(until)?],
    )
    .await
    .map_err(db_failure)?;

    // A 429 also blocks reading earlier receipts on the same account. Extend
    // all still-live records in this transaction, bounded by the owner quota.
    let mut rows = db
        .query(
            "SELECT * FROM join_operations WHERE subject=?1
         AND (retain_until IS NULL OR retain_until>?2)",
            params![subject, integer(now)?],
        )
        .await
        .map_err(db_failure)?;
    let mut changed = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_failure)? {
        let mut entry = decode(row)?;
        if entry.extend_wait(until) {
            changed.push(entry);
        }
    }
    drop(rows);
    for entry in changed {
        save(db, &entry).await?;
    }
    Ok(())
}
