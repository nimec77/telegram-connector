//! Native account reservations and generation activation.

pub(in crate::service) use crate::identity::DIRECT_ISSUER;
use crate::service::storage::{
    AccountGeneration, AccountStore, LINK_RETENTION_SECONDS, RetiredGeneration, StorageError,
    changed, db_failure, integer,
};
use libsql::{Connection, params};

pub(in crate::service) const PENDING_ISSUER: &str = "urn:telegram-connector:pending:v1";

pub(in crate::service) async fn initialize(db: &Connection) -> Result<(), StorageError> {
    // Retiring a generation also invalidates its grants and their token families.
    // The independent group_send_operations delivery ledger remains untouched.
    db.execute_transactional_batch(&format!(
        "{}
         ALTER TABLE generations ADD COLUMN next_logout INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE generations ADD COLUMN logout_delay INTEGER NOT NULL DEFAULT 30;
         CREATE TRIGGER native_unlink AFTER UPDATE OF state ON generations
         WHEN OLD.state='active' AND NEW.state='pending' BEGIN
             DELETE FROM group_send_grants WHERE generation=OLD.id;
         END;
         PRAGMA user_version = 5;",
        super::tokens::SCHEMA,
    ))
    .await
    .map_err(db_failure)?;
    Ok(())
}

// A partial restore may have put legacy rows under a valid marker and version.
// Refuse the database before restart cleanup can alter the foreign sessions.
pub(in crate::service) async fn validate(db: &Connection) -> Result<(), StorageError> {
    let mut mixed = db
        .query(
            "SELECT 1 FROM generations
         WHERE issuer NOT IN (?1, ?2)
            OR (issuer=?1 AND (subject!=id OR state='active'))
            OR (issuer=?2 AND state IN ('starting','verifying'))
            OR (state='active' AND (telegram_id IS NULL OR telegram_id<=0
                                    OR subject!=CAST(telegram_id AS TEXT)))
            OR (state IN ('verifying','pending') AND retired_at IS NULL)
            OR recording_groups!='{}'
            OR logout_delay NOT BETWEEN 30 AND 3600
         UNION ALL SELECT 1 FROM grants LIMIT 1",
            params![PENDING_ISSUER, DIRECT_ISSUER],
        )
        .await
        .map_err(db_failure)?;
    if mixed.next().await.map_err(db_failure)?.is_some() {
        return Err(StorageError::Unavailable);
    }
    Ok(())
}

impl AccountStore {
    // Reserve the next logout attempt before opening the retired session. A timeout,
    // cancellation or crash therefore cannot trigger a rapid reconnect loop.
    pub(in crate::service) async fn claim_logout(
        &self,
        retired: &RetiredGeneration,
        now: u64,
    ) -> Result<bool, StorageError> {
        let claimed = self
            .db
            .lock()
            .await
            .execute(
                "UPDATE generations
             SET next_logout=min(retired_at+?3, ?2+logout_delay),
                 logout_delay=min(3600, logout_delay*2)
             WHERE id=?1 AND state='pending' AND next_logout<=?2 AND retired_at<=?2",
                params![
                    retired.generation().id(),
                    integer(now)?,
                    integer(LINK_RETENTION_SECONDS)?
                ],
            )
            .await
            .map_err(db_failure)?;
        Ok(claimed == 1)
    }

    pub(in crate::service) async fn defer_logout(
        &self,
        retired: &RetiredGeneration,
        until: u64,
    ) -> Result<(), StorageError> {
        self.db
            .lock()
            .await
            .execute(
                "UPDATE generations SET next_logout=min(retired_at+?3, max(next_logout, ?2))
             WHERE id=?1 AND state='pending'",
                params![
                    retired.generation().id(),
                    integer(until)?,
                    integer(LINK_RETENTION_SECONDS)?
                ],
            )
            .await
            .map_err(db_failure)?;
        Ok(())
    }

    /// Consume a verified reservation exactly once. A different returned generation
    /// requires a live session check before the caller may attach this browser.
    pub(in crate::service) async fn activate_direct(
        &self,
        generation: &AccountGeneration,
        verified_id: i64,
        expected_id: Option<i64>,
    ) -> Result<AccountGeneration, StorageError> {
        if !self.is_direct() {
            return Err(StorageError::Conflict);
        }
        let db = self.db.lock().await;
        if verified_id <= 0 || expected_id.is_some_and(|id| id != verified_id) {
            // Leave no association with either identity, but preserve the logout intent.
            db.execute(
                "UPDATE generations SET state='pending'
                 WHERE id=?1 AND issuer=?2 AND state='verifying'",
                params![generation.id(), PENDING_ISSUER],
            )
            .await
            .map_err(db_failure)?;
            return Err(StorageError::Conflict);
        }

        let subject = verified_id.to_string();
        let tx = db.transaction().await.map_err(db_failure)?;
        let mut rows = tx
            .query(
                "SELECT id FROM generations
             WHERE issuer=?1 AND subject=?2 AND telegram_id=?3 AND state='active'",
                params![DIRECT_ISSUER, subject.as_str(), verified_id],
            )
            .await
            .map_err(db_failure)?;
        let current = rows.next().await.map_err(db_failure)?;
        drop(rows);
        let selected = if let Some(row) = current {
            // A second proof can never replace a retained session or reset its
            // rate budget. Attach the pending logout warning to the same owner.
            changed(
                tx.execute(
                    "UPDATE generations SET state='pending', issuer=?3, subject=?4
                 WHERE id=?1 AND issuer=?2 AND state='verifying'",
                    params![generation.id(), PENDING_ISSUER, DIRECT_ISSUER, subject],
                )
                .await
                .map_err(db_failure)?,
            )?;
            self.generation(row.get(0).map_err(db_failure)?)?
        } else {
            changed(
                tx.execute(
                    "UPDATE OR IGNORE generations
                 SET state='active', issuer=?3, subject=?4, telegram_id=?5, retired_at=NULL
                 WHERE id=?1 AND issuer=?2 AND state='verifying'",
                    params![
                        generation.id(),
                        PENDING_ISSUER,
                        DIRECT_ISSUER,
                        subject,
                        verified_id
                    ],
                )
                .await
                .map_err(db_failure)?,
            )?;
            generation.clone()
        };
        tx.commit().await.map_err(db_failure)?;
        Ok(selected)
    }
}
