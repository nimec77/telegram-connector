//! Opt-in, bounded diagnostics. Only committed additions emit timing samples.

use super::{StorageError, Stream, unavailable};
use crate::contracts::groups::Change;
use crate::service::diagnostics::{HttpTotals, Record, STDERR};
use libsql::{Connection, params};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::mpsc::SyncSender;
use std::time::Instant;
use telegram_core::UtcTimestamp;
use telegram_core::streams::{DifferenceStart, UpdateReceipt};

const CAPACITY: usize = 256;

#[derive(Serialize)]
pub(in crate::service) struct Sample {
    event: &'static str,
    stream: String,
    seq: i64,
    source: &'static str,
    recovering: bool,
    socket_read_at: Option<UtcTimestamp>,
    dequeued_at: Option<UtcTimestamp>,
    observed_at: UtcTimestamp,
    insert_at: UtcTimestamp,
    posted_to_socket_ms: Option<i128>,
    posted_to_dequeue_ms: Option<i128>,
    socket_to_dequeue_us: Option<u128>,
    dequeue_to_append_us: Option<u128>,
    append_to_insert_us: u128,
    insert_to_commit_us: u128,
    dropped_before: u64,
}

pub(in crate::service) struct Reporter {
    pub(in crate::service) tx: SyncSender<Record>,
    pub(in crate::service) http: HttpTotals,
    dropped: Mutex<u64>,
}

impl Reporter {
    pub(in crate::service) fn new(tx: SyncSender<Record>) -> Self {
        Self {
            tx,
            http: HttpTotals::default(),
            dropped: Mutex::new(0),
        }
    }

    pub(super) fn configured() -> Option<Self> {
        if std::env::var_os("TELEGRAM_API_CAPTURE_TIMING").as_deref() != Some("1".as_ref()) {
            return None;
        }
        STDERR.as_ref().cloned().map(Self::new)
    }

    fn emit(&self, sample: Sample) {
        let mut sample = Box::new(sample);
        // Accounts share one reporter. Only a successful enqueue consumes prior drops.
        let Ok(mut dropped) = self.dropped.lock() else {
            return;
        };
        let prior = dropped.saturating_add(sample.dropped_before);
        sample.dropped_before = prior;
        *dropped = if self.tx.try_send(Record::Timing(sample)).is_ok() {
            0
        } else {
            prior.saturating_add(1)
        };
    }
}

struct Insert {
    seq: i64,
    posted_at: UtcTimestamp,
    utc: UtcTimestamp,
    instant: Instant,
}

pub(in crate::service) struct Batch {
    source: &'static str,
    recovering: bool,
    receipt: Option<UpdateReceipt>,
    started: Instant,
    entries: VecDeque<Insert>,
    overflow: u64,
}

impl Batch {
    pub(in crate::service) fn new(
        recovering: bool,
        start: Option<DifferenceStart>,
        receipt: Option<UpdateReceipt>,
    ) -> Self {
        let receipt = receipt.filter(|_| start.is_none() && !recovering);
        let source = match start {
            Some(DifferenceStart::Common(_)) => "common_difference",
            Some(DifferenceStart::Channel { .. }) => "channel_difference",
            None if receipt.is_some() => "live",
            None => "unattributed",
        };
        Self {
            source,
            recovering,
            receipt,
            started: Instant::now(),
            entries: VecDeque::new(),
            overflow: 0,
        }
    }

    pub(super) fn inserting(&mut self, seq: i64, change: &Change) {
        let Change::Added { posted_at, .. } = change else {
            return;
        };
        let instant = Instant::now();
        let utc = UtcTimestamp::now();
        if let Ok(posted_at) = UtcTimestamp::parse_rfc3339(posted_at) {
            // Retention always removes a prefix, so preserve the newest samples.
            if self.entries.len() == CAPACITY {
                self.entries.pop_front();
                self.overflow += 1;
            }
            self.entries.push_back(Insert {
                seq,
                posted_at,
                utc,
                instant,
            });
        }
    }

    // Called only when retention removed part of this transaction. A sequence
    // interval may include edits and gaps, which must never count as timing drops.
    pub(super) async fn apply_retention(
        &mut self,
        db: &Connection,
        stream: &Stream,
    ) -> Result<(), StorageError> {
        self.entries.retain(|entry| entry.seq > stream.base_seq);
        if self.overflow == 0 || self.entries.len() < CAPACITY {
            self.overflow = 0;
            return Ok(());
        }
        let first = self.entries[0].seq;
        if first == stream.base_seq + 1 {
            self.overflow = 0;
            return Ok(());
        }
        // Both limits applied. Count only the surviving, unsampled additions
        // without retaining unbounded per-entry metadata in the reader.
        let mut rows = db
            .query(
                "SELECT COUNT(*) FROM group_entries
                 WHERE stream_id = ?1 AND seq > ?2 AND seq < ?3
                 AND json_extract(change, '$.type') = 'added'",
                params![stream.id.as_str(), stream.base_seq, first],
            )
            .await
            .map_err(unavailable)?;
        let row = rows
            .next()
            .await
            .map_err(unavailable)?
            .ok_or(StorageError::Unavailable)?;
        self.overflow =
            u64::try_from(row.get::<i64>(0).map_err(unavailable)?).map_err(unavailable)?;
        Ok(())
    }

    pub(super) fn committed(
        self,
        out: &Reporter,
        id: &str,
        observed_at: UtcTimestamp,
        committed: Instant,
    ) {
        if self.entries.is_empty() {
            return;
        }
        let hash = Sha256::digest(id.as_bytes());
        let prefix = u64::from_be_bytes(hash[..8].try_into().expect("eight-byte SHA-256 prefix"));
        let fingerprint = format!("{prefix:016x}");
        let read = self.receipt.and_then(|r| r.socket_read);
        let dequeued = self.receipt.map(|r| r.dequeued);
        for (index, entry) in self.entries.into_iter().enumerate() {
            out.emit(Sample {
                event: "group_capture_timing",
                stream: fingerprint.clone(),
                seq: entry.seq,
                source: self.source,
                recovering: self.recovering,
                socket_read_at: read.map(|r| r.utc),
                dequeued_at: dequeued.map(|r| r.utc),
                observed_at,
                insert_at: entry.utc,
                posted_to_socket_ms: read.map(|r| (r.utc - entry.posted_at).as_millis()),
                posted_to_dequeue_ms: dequeued.map(|r| (r.utc - entry.posted_at).as_millis()),
                socket_to_dequeue_us: read
                    .zip(dequeued)
                    .and_then(|(r, d)| d.monotonic.checked_duration_since(r.monotonic))
                    .map(|d| d.as_micros()),
                dequeue_to_append_us: dequeued
                    .and_then(|r| self.started.checked_duration_since(r.monotonic))
                    .map(|d| d.as_micros()),
                append_to_insert_us: entry.instant.duration_since(self.started).as_micros(),
                insert_to_commit_us: committed.duration_since(entry.instant).as_micros(),
                dropped_before: if index == 0 { self.overflow } else { 0 },
            });
        }
    }
}
