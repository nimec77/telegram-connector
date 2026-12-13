//! Selection-time boundaries in journal sequence space.

use super::{GroupJournal, StorageError, create_stream, load_stream, unavailable};
use crate::contracts::groups::CursorExpired;
use crate::service::storage::AccountStore;
use libsql::params;
use serde::Serialize;
use telegram_core::UtcTimestamp;

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(in crate::service) enum ReplayStart {
    Known(CursorExpired),
    Truncated(CursorExpired),
    Unknown,
}

#[derive(Clone, Copy)]
pub(in crate::service) enum PeriodOrigin {
    Selection,
    Upgrade,
    Unproven,
}

impl GroupJournal {
    /// Run under the data-root lock before opening accounts or starting capture.
    pub(in crate::service) async fn restore_periods(
        &self,
        store: &AccountStore,
    ) -> Result<(), StorageError> {
        let origin = {
            let db = self.db.lock().await;
            let mut rows = db
                .query("SELECT legacy FROM group_period_restore WHERE id = 1", ())
                .await
                .map_err(unavailable)?;
            let Some(row) = rows.next().await.map_err(unavailable)? else {
                return Ok(());
            };
            if row.get::<i64>(0).map_err(unavailable)? == 1 {
                PeriodOrigin::Upgrade
            } else {
                // An entirely new journal beside an existing selection may replace lost data.
                PeriodOrigin::Unproven
            }
        };
        let mut after = String::new();
        loop {
            let accounts = store.recording_accounts(&after).await?;
            if accounts.is_empty() {
                break;
            }
            for (account, _, _) in accounts {
                let settings = store.recordings(&account).await?;
                let periods: Vec<_> = settings
                    .groups
                    .into_iter()
                    .map(|(group, start)| (group, start.epoch))
                    .collect();
                self.start_periods(account.id(), &periods, origin).await?;
                after = account.id().to_owned();
            }
        }
        self.db
            .lock()
            .await
            .execute("DELETE FROM group_period_restore WHERE id = 1", ())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Prepare additions before consent is published. Only a matching, committed
    /// selection epoch can expose its boundary. The capture lock excludes callbacks.
    pub(in crate::service) async fn start_periods(
        &self,
        generation: &str,
        additions: &[(String, u64)],
        origin: PeriodOrigin,
    ) -> Result<(), StorageError> {
        let db = self.db.lock().await;
        let tx = db.transaction().await.map_err(unavailable)?;
        for (group, epoch) in additions {
            let fresh = create_stream(&tx, generation, group).await?;
            let stream = load_stream(&tx, generation, group).await?;
            // Existing streams may have entries from before owner-managed recording
            // was introduced. Neither the consent revision nor a wall clock can
            // assign untagged historical changes or gaps to this period.
            let start_seq = match origin {
                PeriodOrigin::Selection => Some(stream.last_seq),
                PeriodOrigin::Upgrade if stream.last_seq == 0 => Some(0),
                PeriodOrigin::Upgrade | PeriodOrigin::Unproven => None,
            };
            tx.execute(
                "INSERT INTO group_recording_periods(stream_id, epoch, start_seq, awaiting_capture)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(stream_id) DO UPDATE SET epoch = excluded.epoch,
                     start_seq = excluded.start_seq, avatar_start_seq = NULL
                 WHERE group_recording_periods.epoch != excluded.epoch OR ?5",
                params![
                    stream.id,
                    i64::try_from(*epoch).map_err(unavailable)?,
                    start_seq,
                    i64::from(fresh),
                    i64::from(matches!(origin, PeriodOrigin::Selection))
                ],
            )
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)
    }

    pub(in crate::service) async fn replay_start(
        &self,
        generation: &str,
        binding: &str,
        group: &str,
        epoch: u64,
    ) -> Result<ReplayStart, StorageError> {
        let db = self.db.lock().await;
        let mut stream = load_stream(&db, generation, group).await?;
        let mut rows = db
            .query(
                "SELECT start_seq FROM group_recording_periods WHERE stream_id = ?1 AND epoch = ?2",
                params![
                    stream.id.as_str(),
                    i64::try_from(epoch).map_err(unavailable)?
                ],
            )
            .await
            .map_err(unavailable)?;
        let row = rows
            .next()
            .await
            .map_err(unavailable)?
            .ok_or(StorageError::Unavailable)?;
        let Some(start) = row.get::<Option<i64>>(0).map_err(unavailable)? else {
            return Ok(ReplayStart::Unknown);
        };
        drop(rows);
        self.apply_retention(&db, &mut stream, UtcTimestamp::now().unix_seconds())
            .await?;
        let base = start.max(stream.base_seq);
        let boundary = CursorExpired {
            base_cursor: self
                .cursors
                .scoped(binding, group)
                .issue(&stream.id, base)?,
            base_seq: base.to_string(),
            stream_id: stream.id,
        };
        Ok(if start < base {
            ReplayStart::Truncated(boundary)
        } else {
            ReplayStart::Known(boundary)
        })
    }
}
