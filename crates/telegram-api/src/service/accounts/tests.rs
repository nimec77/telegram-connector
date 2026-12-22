use super::*;
use crate::service::AccountGeneration;
use serde_json::json;
use telegram_core::error::Error;
use telegram_core::rate_limiter::{RateLimiter, RateLimiterTrait as _};
use telegram_core::streams::{ChannelHead, ChannelHeadLookup, StreamLimits, test_support};
use telegram_core::telegram::types::ChannelId;
use tokio::time::Instant;

#[path = "lean_grants.rs"]
mod lean_grants;

struct EmptyChannel;

#[async_trait::async_trait]
impl ChannelHeadLookup for EmptyChannel {
    async fn channel_heads(&self, channels: &[ChannelId]) -> Result<Vec<ChannelHead>, Error> {
        Ok(channels
            .iter()
            .map(|&channel_id| ChannelHead {
                channel_id,
                head_message_id: None,
            })
            .collect())
    }
}

async fn active_account(limiter: Arc<RateLimiter>) -> (ActiveAccount, tempfile::TempDir) {
    let (client, _runner, dir) = telegram_core::telegram::client::stalled_client().await;
    let client = Arc::new(client);
    let (streams, _) = test_support::account_streams(
        Arc::new(EmptyChannel),
        limiter.clone(),
        StreamLimits::default(),
        Arc::new(telegram_core::streams::StreamBudget::new(1024)),
    );
    let operations = AccountOperations::new(Arc::clone(&client), limiter, AccountLimits::default());
    (
        ActiveAccount {
            client,
            operations,
            streams,
            capture: None,
        },
        dir,
    )
}

async fn hosted_fixture() -> (Arc<Hosted>, tempfile::TempDir) {
    let root = tempfile::tempdir().expect("disposable root");
    let config = serde_json::from_value(json!({
        "data_root":root.path(),
        "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["fixture"]
    }))
    .expect("fixture configuration");
    let service = Hosted::open(config)
        .await
        .unwrap_or_else(|_| panic!("fixture service"));
    (service, root)
}

#[test]
fn optional_channel_ceiling_distinguishes_omission_from_empty_and_malformed_lists() {
    let config = json!({
        "data_root":"/unused", "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["fixture"]
    });
    let parse = |value| serde_json::from_value::<super::HostedConfig>(value);
    assert!(parse(config.clone()).unwrap().channel_eligible("42"));
    for (list, permitted) in [
        (json!([]), false),
        (json!(["73"]), false),
        (json!(["42"]), true),
    ] {
        let mut restricted = config.clone();
        restricted["eligible_channels"] = list;
        assert_eq!(parse(restricted).unwrap().channel_eligible("42"), permitted);
    }
    let mut malformed = config;
    malformed["eligible_channels"] = serde_json::Value::Null;
    assert!(parse(malformed).is_err());
}

#[tokio::test]
async fn owner_grant_ceiling_blocks_new_exclusions_and_allows_removing_legacy_entries() {
    use crate::identity_http::{Fixture, browser_config};
    use crate::service::build_router;
    use reqwest::{Client, StatusCode, header};
    let mut issuer = Fixture::start().await;
    let verifier = issuer.read_verifier();
    let root = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({
        "data_root":root.path(), "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["reader","browser-client"], "eligible_channels":["42"],
        "eligible_groups":["chat:42"]
    }))
    .unwrap();
    let hosted = Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("hosted service"));
    let generation = hosted
        .store
        .start(verifier.issuer(), "same-user")
        .await
        .unwrap();
    hosted.store.activate(&generation, 1).await.unwrap();
    hosted
        .store
        .update_grant_with_groups(
            &generation,
            "reader",
            crate::contracts::GrantUpdate {
                expected_revision: 0,
                read: crate::contracts::ReadGrant::Channels(vec!["73".into()]),
                send_enabled: false,
            },
            Some(vec!["supergroup:73".into()]),
        )
        .await
        .unwrap();
    let app = build_router(verifier, browser_config(), Some(hosted)).unwrap();
    let (base, session) = issuer.sign_in_to(app).await;
    let http = Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    let info: crate::contracts::SessionInfo = http
        .get(format!("{base}/v1/session"))
        .header(header::COOKIE, &session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = info.csrf_token.unwrap();
    let save = |revision, channels: &[&str], groups: &[&str]| {
        http.put(format!("{base}/v1/account/grants/reader"))
            .header(header::COOKIE, &session).header(header::ORIGIN, "https://service.example")
            .header("x-csrf-token", &token)
            .json(&json!({"generation":generation.id(),"expected_revision":revision,
                 "read":{"kind":"channels","channel_ids":channels},"group_refs":groups,"send_enabled":false}))
            .send()
    };
    for (channels, groups) in [(&["99"][..], &[][..]), (&[][..], &["chat:99"][..])] {
        assert_eq!(
            save(1, channels, groups).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        save(1, &["42", "73"], &["chat:42", "supergroup:73"])
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        save(2, &["42"], &["chat:42"]).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        save(3, &["42", "73"], &["chat:42"]).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn blocked_stderr_does_not_delay_stream_reports_or_drain() {
    const CHILD: &str = "CONNECTOR_TEST_BLOCKED_DIAGNOSTICS";
    if std::env::var_os(CHILD).is_none() {
        // Holding the process-wide stderr lock must not affect other tests.
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "service::accounts::tests::blocked_stderr_does_not_delay_stream_reports_or_drain",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("TELEGRAM_API_CAPTURE_TIMING", "1")
            .output()
            .expect("run isolated service");
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }

    let (service, _root) = hosted_fixture().await;
    let (locked, ready) = std::sync::mpsc::channel();
    let (drained, done) = std::sync::mpsc::channel();
    let sink = std::thread::spawn(move || {
        let _guard = std::io::stderr().lock();
        locked.send(()).expect("notify runtime");
        // A wall-clock watchdog releases stderr even if the sole Tokio worker stalls.
        done.recv_timeout(Duration::from_secs(2))
    });
    ready.recv().expect("stderr held");
    service.streams.record_rejected_setup();
    service.cancellation.cancel();
    tokio::time::timeout(Duration::from_secs(5), service.wait_drained())
        .await
        .expect("service drained");
    let _ = drained.send(());
    sink.join()
        .expect("sink thread")
        .expect("drain waited on stderr");
}

#[tokio::test]
async fn shutdown_closes_the_reader_even_while_a_request_holds_a_lease() {
    let (service, _root) = hosted_fixture().await;

    let generation: AccountGeneration = service
        .store
        .start("issuer", "subject")
        .await
        .expect("generation");
    let context = OperationContext::new(
        Instant::now() + Duration::from_secs(5),
        CancellationToken::new(),
    );
    let mut client_dir = None;
    let lease = service
        .registry
        .lease(generation.clone(), &context, async |limiter| {
            let (client, dir) = active_account(limiter).await;
            client_dir = Some(dir);
            Ok(client)
        })
        .await
        .expect("account lease");
    lease.limiter().refund(1);
    let reader_closed = lease.client().streams.reader_closed();
    let mut subscriber = lease
        .client()
        .streams
        .subscribe_channel_posts(&[ChannelId::new(42).expect("channel")], &context)
        .await
        .expect("subscription");
    assert!(matches!(
        subscriber.next().await,
        Some(telegram_core::streams::ChannelEvent::Ready(_))
    ));

    service.cancellation.cancel();
    tokio::time::timeout(Duration::from_millis(250), reader_closed.cancelled())
        .await
        .expect("shutdown must close a reader even with a live account lease");
    assert!(lease.cancellation().is_cancelled());
    assert!(!lease.revocation().is_cancelled());
    assert!(matches!(
        subscriber.next().await,
        Some(telegram_core::streams::ChannelEvent::Interrupted(
            telegram_core::streams::InterruptionReason::ServiceDraining,
        ))
    ));
    assert!(subscriber.next().await.is_none());
    assert!(matches!(
        service.registry.reserve(generation, &context),
        Err(super::super::registry::LeaseError::Cancelled)
    ));
}

#[tokio::test]
async fn restarted_shutdown_cannot_extend_the_first_deadline() {
    let (service, _root) = hosted_fixture().await;
    tokio::time::pause();

    let started = Instant::now();
    let deadline = service.begin_draining();
    assert_eq!(deadline, started + Duration::from_secs(10));
    tokio::time::advance(Duration::from_secs(4)).await;
    assert_eq!(service.begin_draining(), deadline);
    tokio::time::timeout_at(deadline, service.wait_drained())
        .await
        .expect("account work joined under the original deadline");
}
