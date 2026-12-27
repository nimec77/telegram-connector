use super::*;
use crate::service::group_changes::GroupMonitoring;
use crate::service::group_journal::timing::Reporter;
use crate::service::group_journal::{GroupJournal, Retention};
use serde_json::json;
use telegram_core::telegram::client::KeepaliveEvent;

#[tokio::test]
async fn replacement_clients_consume_one_unexpected_close_on_next_open_until_retired() {
    let (_root, journal, rx) = fixture(8).await;
    let groups = GroupMonitoring::new(Some(journal), None);
    let create = |generation: &str| {
        groups
            .reconnects
            .observer(groups.journal().expect("journal"), generation)
            .expect("enabled observer")
    };
    let next = || rx.try_recv().expect("connection snapshot").timing_json();
    let first = create("private generation");
    first(KeepaliveEvent::Opened);
    let initial = next();
    first(KeepaliveEvent::Closed { unexpected: true });
    assert_eq!(next()["reconnects"], 0);
    drop(first);
    create("unrelated")(KeepaliveEvent::Opened);
    assert_eq!(next()["reconnects"], 0);
    let failed = create("private generation");
    failed(KeepaliveEvent::IoError);
    assert_eq!(next()["reconnects"], 0);
    drop(failed);
    let replacement = create("private generation");
    replacement(KeepaliveEvent::Opened);
    let opened = next();
    assert_eq!(opened["reconnects"], 1);
    assert_ne!(opened["connection"], initial["connection"]);
    assert!(!opened.to_string().contains("private generation"));
    replacement(KeepaliveEvent::Closed { unexpected: false });
    assert_eq!(next()["reconnects"], 1);
    drop(replacement);
    let deliberate = create("private generation");
    deliberate(KeepaliveEvent::Opened);
    assert_eq!(next()["reconnects"], 0);
    deliberate(KeepaliveEvent::Closed { unexpected: true });
    drop(deliberate);
    next();
    groups.retire("private generation").await.expect("retire");
    create("private generation")(KeepaliveEvent::Opened);
    assert_eq!(next()["reconnects"], 0);
}

#[test]
fn pending_reconnects_are_bounded_and_keep_live_observers_during_churn() {
    let groups = GroupMonitoring::new(None, None);
    let live = groups.reconnects.marker("live");
    live.store(true, Ordering::Relaxed);
    for i in 0..600 {
        groups
            .reconnects
            .marker(&i.to_string())
            .store(true, Ordering::Relaxed);
    }
    assert!(!groups.reconnects.marker("0").load(Ordering::Relaxed));
    assert!(groups.reconnects.marker("599").load(Ordering::Relaxed));
    assert!(groups.reconnects.marker("live").load(Ordering::Relaxed));
}

async fn fixture(capacity: usize) -> (tempfile::TempDir, GroupJournal, mpsc::Receiver<Record>) {
    let root = tempfile::tempdir().expect("private journal directory");
    let mut journal = GroupJournal::open(
        root.path(),
        Retention {
            seconds: 86_400,
            bytes: 64 * 1024 * 1024,
        },
    )
    .await
    .expect("open journal");
    let (tx, rx) = mpsc::sync_channel(capacity);
    journal.timing = Some(Reporter::new(tx));
    (root, journal, rx)
}

#[tokio::test]
async fn http_429s_count_even_when_the_queue_is_full_and_omit_telegram_details() {
    let (_root, mut journal, rx) = fixture(1).await;
    http_rate_limited(&journal, Some(17));
    http_rate_limited(&journal, Some(1));
    assert_eq!(
        rx.try_recv().expect("first HTTP 429").timing_json(),
        json!({
            "event": "hosted_http_429",
            "http_429": 1,
            "retry_after_seconds": 17,
            "dropped_telemetry": 0,
        })
    );
    http_rate_limited(&journal, None);
    assert_eq!(
        rx.try_recv().expect("next HTTP 429").timing_json(),
        json!({
            "event": "hosted_http_429",
            "http_429": 3,
            "retry_after_seconds": null,
            "dropped_telemetry": 1,
        })
    );
    let _reporter = journal.timing.take();
    http_rate_limited(&journal, Some(31));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn reporting_is_opt_in_and_follows_the_shared_control_across_interval_changes() {
    let (_root, mut journal, rx) = fixture(4).await;
    let reconnects = Reconnects::default();
    let first = reconnects.home_keepalive(&journal, "first");
    let second = reconnects.home_keepalive(&journal, "second");
    first.clone().set_recording(Some(5));
    second.set_recording(Some(60));
    first.set_recording(None);
    let enabled = rx.try_recv().expect("start recording").timing_json();
    let independent = rx.try_recv().expect("another account").timing_json();
    let disabled = rx.try_recv().expect("stop recording").timing_json();
    assert_eq!(enabled["interval_seconds"], 5);
    assert_eq!(enabled["recording"], true);
    assert_eq!(independent["interval_seconds"], 60);
    assert_eq!(independent["recording"], true);
    assert_eq!(disabled["interval_seconds"], 60);
    assert_eq!(disabled["recording"], false);
    assert_ne!(independent["connection"], enabled["connection"]);
    assert_eq!(enabled["connection"], disabled["connection"]);
    let _reporter = journal.timing.take();
    let quiet = reconnects.home_keepalive(&journal, "quiet");
    quiet.set_recording(Some(5));
    assert_eq!(quiet.interval_seconds(), 5);
    assert!(rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn ping_snapshots_count_traffic_and_measured_spacing_across_a_full_queue() {
    use tokio::time::{self, Duration, Instant};

    let (tx, rx) = mpsc::sync_channel(1);
    let observe = connection::observer(tx.clone(), Default::default());
    observe(KeepaliveEvent::Opened);
    let initial = rx.try_recv().expect("opened").timing_json();
    assert_eq!(initial["interval_seconds"], 60);
    assert_eq!(initial["reconnects"], 0);
    observe(KeepaliveEvent::Read(55));
    observe(KeepaliveEvent::Write(32));
    observe(KeepaliveEvent::Read(77));
    assert!(rx.try_recv().is_err(), "no per-operation logs");
    let start = Instant::now();
    observe(KeepaliveEvent::Ping { spacing: None });
    time::advance(Duration::from_millis(60_400)).await;
    observe(KeepaliveEvent::Ping {
        spacing: Some(start.elapsed()),
    });
    let first = rx.try_recv().expect("first ping").timing_json();
    assert_eq!(first["pings"], 1);
    assert_eq!(first["ping_spacing_samples"], 0);
    assert_eq!(first["last_ping_spacing_ms"], json!(null));
    assert_eq!(first["socket_reads"], 2);
    assert_eq!(first["socket_writes"], 1);
    assert_eq!(first["bytes_received"], 132);
    assert_eq!(first["bytes_sent"], 32);
    let second = Instant::now();
    time::advance(Duration::from_millis(62_125)).await;
    observe(KeepaliveEvent::Ping {
        spacing: Some(second.elapsed()),
    });
    let third = rx.try_recv().expect("third ping").timing_json();
    assert_eq!(third["pings"], 3);
    assert_eq!(third["last_ping_spacing_ms"], 62_125);
    assert_eq!(third["ping_spacing_samples"], 2);
    assert_eq!(third["ping_spacing_ms_total"], 122_525);
    assert_eq!(third["dropped_telemetry"], 1);
    let independent = connection::observer(tx, Default::default());
    independent(KeepaliveEvent::Opened);
    let other = rx.try_recv().expect("independent socket").timing_json();
    assert_ne!(other["connection"], third["connection"]);
    assert_eq!(other["pings"], 0);
    assert_eq!(other["bytes_received"], 0);
    assert_eq!(other["dropped_telemetry"], 0);
}

#[test]
fn only_an_open_after_an_unexpected_close_counts_as_a_reconnect() {
    let (tx, rx) = mpsc::sync_channel(8);
    let observe = connection::observer(tx, Default::default());
    let report = |event| {
        observe(event);
        rx.try_recv().expect("lifecycle report").timing_json()
    };
    let opened = report(KeepaliveEvent::Opened);
    assert_eq!(opened["opens"], 1);
    assert_eq!(opened["reconnects"], 0);
    assert_eq!(report(KeepaliveEvent::IoError)["io_errors"], 1);
    let loss = report(KeepaliveEvent::Closed { unexpected: true });
    assert_eq!(loss["reason"], "unexpected_close");
    assert_eq!(loss["reconnects"], 0);
    let recovered = report(KeepaliveEvent::Opened);
    assert_eq!(recovered["opens"], 2);
    assert_eq!(recovered["reconnects"], 1);
    let shutdown = report(KeepaliveEvent::Closed { unexpected: false });
    assert_eq!(shutdown["reason"], "planned_close");
    assert_eq!(shutdown["closes"], 2);
    assert_eq!(shutdown["unexpected_closes"], 1);
    assert_eq!(report(KeepaliveEvent::Opened)["reconnects"], 1);
}

#[test]
fn telegram_errors_expose_only_safe_totals_category_and_applicable_delay() {
    let (tx, rx) = mpsc::sync_channel(4);
    let observe = connection::observer(tx, Default::default());
    observe(KeepaliveEvent::FloodWait {
        retry_after_seconds: Some(37),
    });
    observe(KeepaliveEvent::RpcError);
    let flood = rx.try_recv().expect("flood wait").timing_json();
    assert!(flood["connection"].is_u64());
    assert_eq!(
        flood,
        json!({
            "event": "group_capture_connection",
            "connection": flood["connection"],
            "reason": "flood_wait",
            "recording": false,
            "interval_seconds": 60,
            "pings": 0,
            "last_ping_spacing_ms": null,
            "ping_spacing_samples": 0,
            "ping_spacing_ms_total": 0,
            "socket_reads": 0,
            "socket_writes": 0,
            "bytes_received": 0,
            "bytes_sent": 0,
            "opens": 0,
            "closes": 0,
            "unexpected_closes": 0,
            "reconnects": 0,
            "io_errors": 0,
            "flood_waits": 1,
            "rpc_errors": 0,
            "retry_after_seconds": 37,
            "dropped_telemetry": 0,
        })
    );
    let other = rx.try_recv().expect("unrelated error").timing_json();
    assert_eq!(other["reason"], "rpc_error");
    assert_eq!(other["rpc_errors"], 1);
    assert_eq!(other["flood_waits"], 1);
    assert_eq!(other["retry_after_seconds"], json!(null));
}
