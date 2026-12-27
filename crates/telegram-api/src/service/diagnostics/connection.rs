//! One set of cumulative counters per hosted home sender, shared across socket replacements.

use super::{Record, add, increment};
use serde::Serialize;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::Ordering::{AcqRel, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::mpsc::SyncSender;
use telegram_core::telegram::client::KeepaliveEvent;

pub(super) fn observer(
    tx: SyncSender<Record>,
    awaiting_reconnect: Arc<AtomicBool>,
) -> Arc<dyn Fn(KeepaliveEvent) + Send + Sync> {
    // Process-local ordinal only. The observer never sees an account, peer or session.
    static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);
    let connection = increment(&NEXT_CONNECTION);
    let counters = Counters {
        awaiting_reconnect,
        ..Default::default()
    };
    Arc::new(move |event| {
        if let Some(snapshot) = counters.observe(connection, event)
            && tx.try_send(Record::Connection(Box::new(snapshot))).is_err()
        {
            increment(&counters.dropped_telemetry);
        }
    })
}

// Recording controls can race the socket task. Independent counters keep the read/write
// paths lock-free even during an interval change. Each snapshot freezes their values
// before enqueue, so a slow writer never attributes later traffic to an earlier ping.
#[derive(Default)]
struct Counters {
    recording_interval: AtomicU32,
    awaiting_reconnect: Arc<AtomicBool>,
    pings: AtomicU64,
    last_ping_spacing_ms: AtomicU64,
    ping_spacing_samples: AtomicU64,
    ping_spacing_ms_total: AtomicU64,
    socket_reads: AtomicU64,
    socket_writes: AtomicU64,
    bytes_received: AtomicU64,
    bytes_sent: AtomicU64,
    opens: AtomicU64,
    closes: AtomicU64,
    unexpected_closes: AtomicU64,
    reconnects: AtomicU64,
    io_errors: AtomicU64,
    flood_waits: AtomicU64,
    rpc_errors: AtomicU64,
    dropped_telemetry: AtomicU64,
}

#[derive(Serialize)]
pub(in crate::service) struct Snapshot {
    event: &'static str,
    connection: u64,
    reason: &'static str,
    recording: bool,
    interval_seconds: u32,
    retry_after_seconds: Option<u32>,
    pings: u64,
    last_ping_spacing_ms: Option<NonZeroU64>,
    ping_spacing_samples: u64,
    ping_spacing_ms_total: u64,
    socket_reads: u64,
    socket_writes: u64,
    bytes_received: u64,
    bytes_sent: u64,
    opens: u64,
    closes: u64,
    unexpected_closes: u64,
    reconnects: u64,
    io_errors: u64,
    flood_waits: u64,
    rpc_errors: u64,
    dropped_telemetry: u64,
}

impl Counters {
    fn observe(&self, connection: u64, event: KeepaliveEvent) -> Option<Snapshot> {
        let mut retry_after_seconds = None;
        let reason = match event {
            KeepaliveEvent::Read(bytes) => {
                increment(&self.socket_reads);
                add(&self.bytes_received, bytes as u64);
                return None;
            }
            KeepaliveEvent::Write(bytes) => {
                increment(&self.socket_writes);
                add(&self.bytes_sent, bytes as u64);
                return None;
            }
            KeepaliveEvent::Opened => {
                increment(&self.opens);
                self.last_ping_spacing_ms.store(0, Relaxed);
                if self.awaiting_reconnect.swap(false, AcqRel) {
                    increment(&self.reconnects);
                }
                "opened"
            }
            KeepaliveEvent::Closed { unexpected } => {
                increment(&self.closes);
                if unexpected {
                    self.awaiting_reconnect.store(true, Release);
                    increment(&self.unexpected_closes);
                    "unexpected_close"
                } else {
                    "planned_close"
                }
            }
            KeepaliveEvent::IoError => {
                increment(&self.io_errors);
                "io_error"
            }
            KeepaliveEvent::Ping { spacing } => {
                increment(&self.pings);
                if let Some(spacing) = spacing {
                    let ms = u64::try_from(spacing.as_millis()).unwrap_or(u64::MAX);
                    increment(&self.ping_spacing_samples);
                    add(&self.ping_spacing_ms_total, ms);
                    self.last_ping_spacing_ms.store(ms, Relaxed);
                }
                "ping"
            }
            KeepaliveEvent::Recording {
                interval_seconds,
                active,
            } => {
                self.recording_interval
                    .store(if active { interval_seconds } else { 0 }, Relaxed);
                "recording"
            }
            KeepaliveEvent::FloodWait {
                retry_after_seconds: delay,
            } => {
                increment(&self.flood_waits);
                retry_after_seconds = delay;
                "flood_wait"
            }
            KeepaliveEvent::RpcError => {
                increment(&self.rpc_errors);
                "rpc_error"
            }
        };
        let interval = self.recording_interval.load(Relaxed);
        Some(Snapshot {
            event: "group_capture_connection",
            connection,
            reason,
            recording: interval != 0,
            interval_seconds: if interval == 0 { 60 } else { interval },
            retry_after_seconds,
            pings: self.pings.load(Relaxed),
            last_ping_spacing_ms: NonZeroU64::new(self.last_ping_spacing_ms.load(Relaxed)),
            ping_spacing_samples: self.ping_spacing_samples.load(Relaxed),
            ping_spacing_ms_total: self.ping_spacing_ms_total.load(Relaxed),
            socket_reads: self.socket_reads.load(Relaxed),
            socket_writes: self.socket_writes.load(Relaxed),
            bytes_received: self.bytes_received.load(Relaxed),
            bytes_sent: self.bytes_sent.load(Relaxed),
            opens: self.opens.load(Relaxed),
            closes: self.closes.load(Relaxed),
            unexpected_closes: self.unexpected_closes.load(Relaxed),
            reconnects: self.reconnects.load(Relaxed),
            io_errors: self.io_errors.load(Relaxed),
            flood_waits: self.flood_waits.load(Relaxed),
            rpc_errors: self.rpc_errors.load(Relaxed),
            dropped_telemetry: self.dropped_telemetry.load(Relaxed),
        })
    }
}
