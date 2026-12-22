//! Best-effort hosted diagnostics share a bounded queue for the process-wide stderr sink.

use super::group_journal::timing::Sample;
use std::io::Write as _;
use std::sync::LazyLock;
use std::sync::mpsc::{self, SyncSender};
use telegram_core::streams::StreamDiagnostics;

pub(super) enum Record {
    Timing(Box<Sample>),
    Streams(usize, StreamDiagnostics),
}

impl Record {
    fn line(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::Timing(sample) => serde_json::to_string(sample),
            Self::Streams(subscribers, totals) => Ok(format!(
                "Channel streams active_readers={} subscriptions={} queued_bytes={} rejected_setups={} slow_consumers={} upstream_disconnects={} membership_losses={} service_drains={}",
                totals.active_readers,
                subscribers,
                totals.queued_bytes,
                totals.rejected_setups,
                totals.slow_consumers,
                totals.upstream_disconnects,
                totals.membership_losses,
                totals.service_drains
            )),
        }
    }

    #[cfg(test)]
    pub(super) fn timing_json(&self) -> serde_json::Value {
        serde_json::from_str(&self.line().expect("serialize timing record")).expect("timing JSON")
    }
}

// Keep stderr's lock off account readers and the maintenance and shutdown paths.
// A failed writer leaves the service running without diagnostics.
pub(super) static STDERR: LazyLock<Option<SyncSender<Record>>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel::<Record>(256);
    std::thread::Builder::new()
        .name("api-diagnostics".into())
        .spawn(move || {
            for record in rx {
                let Ok(line) = record.line() else {
                    continue;
                };
                if writeln!(std::io::stderr(), "{line}").is_err() {
                    break;
                }
            }
        })
        .ok()
        .map(|_| tx)
});
