//! Best-effort hosted diagnostics share a bounded queue for the process-wide stderr sink.

use super::group_journal::GroupJournal;
use super::group_journal::timing::Sample;
use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, LazyLock, Mutex};
use telegram_core::streams::StreamDiagnostics;
use telegram_core::telegram::client::{
    DiscoveryStage, FolderStop, HomeKeepalive, KeepaliveEvent, ListCoverage,
};

mod connection;
#[cfg(test)]
mod tests;

// A dead reader may evict its entire client. Keep only a pending reconnect bit
// across replacements, independent of limiter retention and account admission.
#[derive(Default)]
pub(super) struct Reconnects {
    markers: Mutex<VecDeque<(String, Arc<AtomicBool>)>>,
}

impl Reconnects {
    pub(super) fn home_keepalive(&self, journal: &GroupJournal, generation: &str) -> HomeKeepalive {
        HomeKeepalive::new(self.observer(journal, generation))
    }

    fn observer(
        &self,
        journal: &GroupJournal,
        generation: &str,
    ) -> Option<Arc<dyn Fn(KeepaliveEvent) + Send + Sync>> {
        let reporter = journal.timing.as_ref()?;
        Some(connection::observer(
            reporter.tx.clone(),
            self.marker(generation),
        ))
    }

    fn marker(&self, generation: &str) -> Arc<AtomicBool> {
        // Up to 256 active accounts plus room for dormant generations. Only
        // setup and retirement touch this lock. Socket callbacks use atomics.
        const CAPACITY: usize = 512;
        let Ok(mut markers) = self.markers.lock() else {
            return Arc::default();
        };
        markers.retain(|(_, flag)| Arc::strong_count(flag) > 1 || flag.load(Ordering::Acquire));
        if let Some((_, flag)) = markers.iter().find(|(key, _)| key == generation) {
            return Arc::clone(flag);
        }
        if markers.len() == CAPACITY {
            let Some(oldest) = markers
                .iter()
                .position(|(_, flag)| Arc::strong_count(flag) == 1)
            else {
                return Arc::default();
            };
            markers.remove(oldest);
        }
        let flag = Arc::new(AtomicBool::new(false));
        markers.push_back((generation.to_owned(), Arc::clone(&flag)));
        flag
    }

    pub(super) fn retire(&self, generation: &str) {
        if let Ok(mut markers) = self.markers.lock() {
            markers.retain(|(key, _)| key != generation);
        }
    }
}

#[derive(Default)]
pub(super) struct HttpTotals {
    rate_limited: AtomicU64,
    dropped: AtomicU64,
}

fn increment(counter: &AtomicU64) -> u64 {
    add(counter, 1)
}

fn add(counter: &AtomicU64, value: u64) -> u64 {
    let prior = counter.update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        n.saturating_add(value)
    });
    prior.saturating_add(value)
}

// HTTP limits are journal-wide. Requests can fail before selecting a Telegram account.
pub(super) fn http_rate_limited(journal: &GroupJournal, retry_after_seconds: Option<u64>) {
    let Some(reporter) = &journal.timing else {
        return;
    };
    let record = Record::Http429 {
        http_429: increment(&reporter.http.rate_limited),
        retry_after_seconds,
        dropped_telemetry: reporter.http.dropped.load(Ordering::Relaxed),
    };
    if reporter.tx.try_send(record).is_err() {
        increment(&reporter.http.dropped);
    }
}

pub(super) enum Record {
    JoinHttp(JoinRoute, axum::http::StatusCode),
    GroupCheck(GroupCheck),
    Timing(Box<Sample>),
    Connection(Box<connection::Snapshot>),
    Streams(usize, StreamDiagnostics),
    Http429 {
        http_429: u64,
        retry_after_seconds: Option<u64>,
        dropped_telemetry: u64,
    },
}

impl Record {
    fn line(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::JoinHttp(route, status) => serde_json::to_string(&serde_json::json!({
                "event": "telegram_join_http",
                "stage": route,
                "status": status.as_u16(),
            })),
            Self::GroupCheck(check) => {
                let mut event = serde_json::json!({
                    "event":"telegram_group_check",
                    "stage":check.stage,
                    "outcome":check.outcome,
                });
                if let Some(discovery) = &check.discovery {
                    event["discovery"] = serde_json::to_value(discovery)?;
                }
                if let Some(coverage) = check.joined_list {
                    event["joined_list"] = serde_json::to_value(coverage)?;
                }
                serde_json::to_string(&event)
            }
            Self::Timing(sample) => serde_json::to_string(sample),
            Self::Connection(snapshot) => serde_json::to_string(snapshot),
            Self::Http429 {
                http_429,
                retry_after_seconds,
                dropped_telemetry,
            } => serde_json::to_string(&serde_json::json!({
                "event": "hosted_http_429",
                "http_429": http_429,
                "retry_after_seconds": retry_after_seconds,
                "dropped_telemetry": dropped_telemetry,
            })),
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

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum JoinRoute {
    Intent,
    Review,
    Decision,
    Status,
}

// Only closed, low-cardinality fields may reach the process-wide stderr sink.
pub(super) struct GroupCheck {
    stage: CheckStage,
    outcome: CheckOutcome,
    discovery: Option<GroupDiscovery>,
    joined_list: Option<ListCoverage>,
}

#[derive(serde::Serialize)]
pub(super) struct GroupDiscovery {
    pub main: FolderStop,
    pub archive: FolderStop,
    pub rows: Vec<DiscoveryRow>,
}

#[derive(serde::Serialize)]
pub(super) struct DiscoveryRow {
    pub ordinal: usize,
    pub stage: DiscoveryPath,
    pub outcome: CheckOutcome,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DiscoveryPath {
    Direct,
    Alias,
    #[serde(untagged)]
    Dialog(DiscoveryStage),
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckStage {
    Authorization,
    Request,
    Policy,
    Binding,
    Account,
    Identity,
    Resolution,
    Membership,
    JoinedList,
    Revalidation,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckOutcome {
    Complete,
    Verified,
    ConnectionRequired,
    Refused,
    RateLimited,
    Timeout,
    Unavailable,
    #[serde(untagged)]
    Unresolved(crate::contracts::telegram_auth::MembershipReason),
}

pub(super) fn group_check(
    stage: CheckStage,
    outcome: CheckOutcome,
    discovery: Option<GroupDiscovery>,
    joined_list: Option<ListCoverage>,
) {
    if let Some(tx) = STDERR.as_ref() {
        let _ = tx.try_send(Record::GroupCheck(GroupCheck {
            stage,
            outcome,
            discovery,
            joined_list,
        }));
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
