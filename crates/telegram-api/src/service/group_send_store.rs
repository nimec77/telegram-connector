//! Durable, owner-scoped dispatch evidence. No plaintext drafts or retry queue.

use super::storage::AccountStore;
use crate::contracts::{GroupSendReceipt, GroupSendRequest};
use hmac::{Hmac, KeyInit, Mac};
use libsql::{Connection, Transaction, TransactionBehavior, params};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::sync::Arc;
use subtle::ConstantTimeEq;

#[derive(Clone, Copy)]
pub(super) struct Owner<'a> {
    pub(super) issuer: &'a str,
    pub(super) subject: &'a str,
    pub(super) client: &'a str,
}

pub(super) enum Reservation<T> {
    New(T),
    Existing(Outcome),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Outcome {
    Pending,
    Sent(GroupSendReceipt),
    NotSent {
        status: u16,
        code: String,
        retryable: bool,
        retry_after_seconds: Option<u64>,
    },
    Unknown,
}

impl Outcome {
    fn abandoned_reservation() -> Self {
        Self::NotSent {
            status: 503,
            code: "service_unavailable".into(),
            retryable: false,
            retry_after_seconds: None,
        }
    }
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub(super) enum StoreError {
    #[error("group send storage unavailable")]
    Unavailable,
    #[error("conflicting operation")]
    Conflict,
    #[error("operation unavailable")]
    Missing,
    #[error("invalid operation id")]
    Invalid,
    #[error("group send capacity exhausted")]
    Full,
}

impl From<libsql::Error> for StoreError {
    fn from(_: libsql::Error) -> Self {
        Self::Unavailable
    }
}

const RETENTION: i64 = 86_400;
// Maximum hosted request duration plus the bounded completion window.
const MAX_PENDING: i64 = 120 + 30;

pub(super) struct GroupSendStore {
    accounts: Arc<AccountStore>,
    key: SecretString,
    per_generation: i64,
    total: i64,
    #[cfg(test)]
    test_now: Option<std::sync::atomic::AtomicU64>,
}

pub(super) fn valid_operation_id(id: &str) -> bool {
    operation_timestamp(id).is_some()
}

fn operation_timestamp(id: &str) -> Option<i64> {
    let (timestamp, nonce) = id.split_once('-')?;
    if timestamp.starts_with('0')
        || !timestamp.bytes().all(|b| b.is_ascii_digit())
        || nonce.len() != 32
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    timestamp.parse().ok()
}

struct Record {
    generation: String,
    group_ref: String,
    fingerprint: Vec<u8>,
    expires_at: Option<i64>,
    outcome: Option<String>,
}

impl Record {
    async fn find(db: &Connection, owner: Owner<'_>, id: &str) -> Result<Option<Self>, StoreError> {
        let mut rows = db
            .query(
                "SELECT generation, group_ref, fingerprint, expires_at, outcome
             FROM group_send_operations
             WHERE issuer=?1 AND subject=?2 AND client=?3 AND operation_id=?4",
                params![owner.issuer, owner.subject, owner.client, id],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(Self {
            generation: row.get(0)?,
            group_ref: row.get(1)?,
            fingerprint: row.get(2)?,
            expires_at: row.get(3)?,
            outcome: row.get(4)?,
        }))
    }

    fn outcome(&self, now: i64) -> Result<Outcome, StoreError> {
        if self.expires_at.is_some_and(|end| end <= now) {
            return Err(StoreError::Missing);
        }
        match &self.outcome {
            None => Ok(Outcome::Pending),
            Some(json) => serde_json::from_str(json).map_err(|_| StoreError::Unavailable),
        }
    }
}

impl GroupSendStore {
    pub(super) fn try_new(
        accounts: Arc<AccountStore>,
        key: SecretString,
        per_generation: usize,
        total: usize,
    ) -> Result<Self, StoreError> {
        if key.expose_secret().trim().len() < 32 || per_generation == 0 || total == 0 {
            return Err(StoreError::Unavailable);
        }
        Ok(Self {
            accounts,
            key,
            per_generation: i64::try_from(per_generation).map_err(|_| StoreError::Unavailable)?,
            total: i64::try_from(total).map_err(|_| StoreError::Unavailable)?,
            #[cfg(test)]
            test_now: None,
        })
    }

    fn now(&self) -> Result<i64, StoreError> {
        #[cfg(test)]
        if let Some(clock) = &self.test_now {
            return i64::try_from(clock.load(std::sync::atomic::Ordering::Relaxed))
                .map_err(|_| StoreError::Unavailable);
        }
        let seconds = crate::identity::unix_now().map_err(|_| StoreError::Unavailable)?;
        i64::try_from(seconds).map_err(|_| StoreError::Unavailable)
    }

    fn mac(&self, fields: &[&str]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.expose_secret().as_bytes())
            .expect("HMAC accepts every key length");
        for field in fields {
            mac.update(&(field.len() as u64).to_be_bytes());
            mac.update(field.as_bytes());
        }
        mac.finalize().into_bytes().to_vec()
    }

    fn fingerprint(&self, owner: Owner<'_>, req: &GroupSendRequest) -> Vec<u8> {
        self.mac(&[
            "group-send-request-v1",
            owner.issuer,
            owner.subject,
            owner.client,
            &req.operation_id,
            &req.expected_generation,
            &req.expected_revision.to_string(),
            &req.expected_telegram_user_id,
            &req.group_ref,
            &req.reply_to_message_id
                .map_or_else(String::new, |id| id.to_string()),
            &req.text,
        ])
    }

    // Call with the account connection locked. Local SQLite rolls back an
    // uncommitted transaction on drop, including cancellation and early returns.
    async fn begin(
        &self,
        db: &Connection,
        startup: bool,
    ) -> Result<(Transaction, i64), StoreError> {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .await?;
        let now = self.now()?;
        let key_check = self.mac(&["group-send-key-v1"]);
        if startup {
            tx.execute(
                "INSERT INTO group_send_meta(singleton, key_check, clock_floor)
                 SELECT 1, ?1, ?2 WHERE NOT EXISTS (SELECT 1 FROM group_send_operations)
                 ON CONFLICT(singleton) DO NOTHING",
                params![key_check.clone(), now],
            )
            .await?;
        }
        // Commit the high-water mark with every write, most importantly each
        // prune. A clock rollback can never make a pruned operation fresh again.
        let changed = tx
            .execute(
                "UPDATE group_send_meta SET clock_floor=?1
             WHERE singleton=1 AND key_check=?2 AND clock_floor<=?1",
                params![now, key_check],
            )
            .await?;
        if changed != 1 || now <= 0 || now.checked_add(RETENTION).is_none() {
            return Err(StoreError::Unavailable);
        }
        Ok((tx, now))
    }

    /// Check the immutable binding before admitting new work. The synchronous
    /// callback runs only for a fresh ID, with the reservation transaction open.
    pub(super) async fn reserve<T>(
        &self,
        owner: Owner<'_>,
        req: &GroupSendRequest,
        admit: impl FnOnce() -> Result<T, StoreError>,
    ) -> Result<Reservation<T>, StoreError> {
        let timestamp = operation_timestamp(&req.operation_id).ok_or(StoreError::Invalid)?;
        let fingerprint = self.fingerprint(owner, req);
        let db = self.accounts.db.lock().await;
        let (tx, now) = self.begin(&db, false).await?;
        if let Some(record) = Record::find(&tx, owner, &req.operation_id).await? {
            if !bool::from(fingerprint.ct_eq(&record.fingerprint)) {
                return Err(StoreError::Conflict);
            }
            return Ok(Reservation::Existing(record.outcome(now)?));
        }
        if !(now - 120..=now + 30).contains(&timestamp) {
            return Err(StoreError::Invalid);
        }
        let permit = admit()?;
        let inserted = tx.execute(
            "INSERT INTO group_send_operations
             (issuer, subject, client, operation_id, generation, group_ref, fingerprint, reserved_at, state)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'reserved'
             WHERE (SELECT count(*) FROM group_send_operations WHERE generation=?5) < ?9
             AND (SELECT count(*) FROM group_send_operations) < ?10",
            params![owner.issuer, owner.subject, owner.client, req.operation_id.as_str(),
                req.expected_generation.as_str(), req.group_ref.as_str(), fingerprint, now,
                self.per_generation, self.total],
        ).await?;
        if inserted != 1 {
            return Err(StoreError::Full);
        }
        tx.commit().await?;
        Ok(Reservation::New(permit))
    }

    /// The caller checks continued permission for the returned group before
    /// disclosing any part of this outcome, including pending status.
    pub(super) async fn lookup(
        &self,
        owner: Owner<'_>,
        generation: &str,
        operation_id: &str,
    ) -> Result<(String, Outcome), StoreError> {
        if !valid_operation_id(operation_id) {
            return Err(StoreError::Missing);
        }
        let db = self.accounts.db.lock().await;
        let now = self.now()?;
        let mut rows = db.query(
            "SELECT 1 FROM group_send_meta WHERE singleton=1 AND key_check=?1 AND clock_floor<=?2",
            params![self.mac(&["group-send-key-v1"]), now],
        ).await?;
        if rows.next().await?.is_none() {
            return Err(StoreError::Unavailable);
        }
        let record = Record::find(&db, owner, operation_id)
            .await?
            .filter(|record| record.generation == generation)
            .ok_or(StoreError::Missing)?;
        let outcome = record.outcome(now)?;
        Ok((record.group_ref, outcome))
    }

    /// Only the holder of the account transition lock may cross this gate.
    pub(super) async fn mark_dispatching(
        &self,
        owner: Owner<'_>,
        req: &GroupSendRequest,
    ) -> Result<(), StoreError> {
        let db = self.accounts.db.lock().await;
        let (tx, _) = self.begin(&db, false).await?;
        let changed = tx
            .execute(
                "UPDATE group_send_operations SET state='dispatching'
             WHERE issuer=?1 AND subject=?2 AND client=?3 AND operation_id=?4
               AND fingerprint=?5 AND state='reserved'",
                params![
                    owner.issuer,
                    owner.subject,
                    owner.client,
                    req.operation_id.as_str(),
                    self.fingerprint(owner, req)
                ],
            )
            .await?;
        if changed != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn finish(
        &self,
        owner: Owner<'_>,
        req: &GroupSendRequest,
        outcome: &Outcome,
    ) -> Result<Outcome, StoreError> {
        if matches!(outcome, Outcome::Pending) {
            return Err(StoreError::Conflict);
        }
        let db = self.accounts.db.lock().await;
        let (tx, now) = self.begin(&db, false).await?;
        // The worker has stopped. A timeout or failed commit may have left
        // either side of the dispatch marker. Only a still-reserved record
        // proves that the first poll could not have happened.
        let outcome = if matches!(outcome, Outcome::Unknown)
            && tx
                .query(
                    "SELECT 1 FROM group_send_operations WHERE issuer=?1 AND subject=?2
              AND client=?3 AND operation_id=?4 AND state='reserved'",
                    params![
                        owner.issuer,
                        owner.subject,
                        owner.client,
                        req.operation_id.as_str()
                    ],
                )
                .await?
                .next()
                .await?
                .is_some()
        {
            Outcome::abandoned_reservation()
        } else {
            outcome.clone()
        };
        let json = serde_json::to_string(&outcome).map_err(|_| StoreError::Unavailable)?;
        let changed = tx
            .execute(
                "UPDATE group_send_operations SET state='terminal', outcome=?6, expires_at=?7
             WHERE issuer=?1 AND subject=?2 AND client=?3 AND operation_id=?4
               AND fingerprint=?5 AND (state='dispatching' OR (state='reserved' AND ?8=1))",
                params![
                    owner.issuer,
                    owner.subject,
                    owner.client,
                    req.operation_id.as_str(),
                    self.fingerprint(owner, req),
                    json,
                    now + RETENTION,
                    i64::from(matches!(outcome, Outcome::NotSent { .. }))
                ],
            )
            .await?;
        if changed != 1 {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Startup holds the exclusive root lock before any worker is admitted.
    /// During service, only settle orphans older than the longest worker lifetime.
    pub(super) async fn recover_and_prune(&self, startup: bool) -> Result<(), StoreError> {
        let db = self.accounts.db.lock().await;
        let (tx, now) = self.begin(&db, startup).await?;
        let cutoff = if startup { i64::MAX } else { now - MAX_PENDING };
        let not_sent = serde_json::to_string(&Outcome::abandoned_reservation())
            .map_err(|_| StoreError::Unavailable)?;
        let unknown =
            serde_json::to_string(&Outcome::Unknown).map_err(|_| StoreError::Unavailable)?;
        loop {
            let settled = tx
                .execute(
                    "UPDATE group_send_operations SET state='terminal', expires_at=?1,
                 outcome=CASE state WHEN 'reserved' THEN ?2 ELSE ?3 END
                 WHERE rowid IN (SELECT rowid FROM group_send_operations
                   WHERE expires_at IS NULL AND reserved_at < ?4 ORDER BY reserved_at LIMIT 500)",
                    params![now + RETENTION, not_sent.as_str(), unknown.as_str(), cutoff],
                )
                .await?;
            if !startup || settled < 500 {
                break;
            }
        }
        tx.execute(
            "DELETE FROM group_send_operations WHERE rowid IN (
                SELECT rowid FROM group_send_operations
                WHERE expires_at<=?1 ORDER BY expires_at LIMIT 500)",
            [now],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
