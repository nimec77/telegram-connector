use crate::contracts::{GrantUpdate, ReadGrant};
use crate::identity::Audience;
use crate::identity_http::{Fixture as Issuer, browser_config};
use crate::service::accounts::Hosted;
use crate::service::sends::fixture::SendFixture;
use crate::service::{AccountGeneration, HostedConfig, build_router};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

const SCOPE: &str = "telegram.group_send";

fn config(root: &std::path::Path) -> Value {
    json!({"data_root":root,"telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["writer","other"],"sending_enabled":true,
        "group_text_clients":{"writer":["supergroup:42"]}})
}

struct Server {
    hosted: Arc<Hosted>,
    generation: AccountGeneration,
    http: reqwest::Client,
    base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        self.hosted.begin_draining();
    }
}

impl Server {
    async fn start(issuer: &Issuer, config: Value) -> Self {
        let mut settings: HostedConfig =
            serde_json::from_value(config).expect("writer configuration");
        settings.set_group_send_key(secrecy::SecretString::from("a".repeat(32)));
        let hosted = Hosted::open(settings)
            .await
            .unwrap_or_else(|_| panic!("open writer"));
        let verifier = issuer.read_verifier();
        let generation = if let Some(active) = hosted
            .store
            .active(verifier.issuer(), "same-user")
            .await
            .unwrap()
        {
            active
        } else {
            let generation = hosted
                .store
                .start(verifier.issuer(), "same-user")
                .await
                .unwrap();
            hosted.store.activate(&generation, 101).await.unwrap();
            hosted
                .store
                .update_grant(
                    &generation,
                    "writer",
                    GrantUpdate {
                        expected_revision: 0,
                        read: ReadGrant::AllJoined,
                        send_enabled: true,
                    },
                )
                .await
                .unwrap();
            generation
        };
        assert!(hosted.send_fixture.set(SendFixture::default()).is_ok());
        let app = build_router(verifier, browser_config(), Some(Arc::clone(&hosted))).expect("app");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            hosted,
            generation,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(6))
                .build()
                .unwrap(),
            base,
            task,
        }
    }
}

#[tokio::test]
async fn group_send_restricts_legacy_clients_before_any_lease() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let old = issuer.direct_token(
        Audience::Api,
        "writer",
        "telegram.send telegram.read telegram.link",
    );
    let delegated = issuer.group_token(
        "writer",
        "telegram.read telegram.send",
        json!({"act":{"sub":"mcp-gateway"}}),
    );
    for path in [
        "account",
        "channels",
        "session",
        "groups/recordings",
        "capabilities",
    ] {
        let response = server
            .http
            .get(format!("{}/v1/{path}", server.base))
            .bearer_auth(if path == "capabilities" {
                &delegated
            } else {
                &old
            })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path}");
    }
    for path in [
        "messages/send",
        "messages/send-media",
        "uploads",
        "messages/search",
    ] {
        let response = server
            .http
            .post(format!("{}/v1/{path}", server.base))
            .bearer_auth(&old)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path}");
    }
    let context = format!("{}/v1/group-sends/context", server.base);
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    for bearer in [
        old,
        delegated,
        issuer.direct_token(Audience::Api, "other", SCOPE),
        token.clone(),
    ] {
        let response = server
            .http
            .get(&context)
            .bearer_auth(bearer)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert!(!response.text().await.unwrap().contains("101"));
    }
    for with_bearer in [false, true] {
        let mut req = server
            .http
            .get(&context)
            .header("Cookie", "__Host-tg_session=fake");
        if with_bearer {
            req = req.bearer_auth(&token);
        }
        assert_eq!(req.send().await.unwrap().status(), 401);
    }
    assert_eq!(server.hosted.send_fixture.get().unwrap().dispatches(), 0);
    assert_eq!(
        server
            .hosted
            .lease_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn group_send_rejects_invalid_or_ambiguous_registration() {
    let root = tempfile::tempdir().unwrap();
    for map in [
        json!({"unknown":[]}),
        json!({"writer":["chat:42"]}),
        json!({"writer":["supergroup:042"]}),
        json!({"writer":["supergroup:42","supergroup:42"]}),
        json!({"writer":(1..=21).map(|n|format!("supergroup:{n}")).collect::<Vec<_>>()}),
    ] {
        let mut value = config(root.path());
        value["group_text_clients"] = map;
        if let Ok(mut settings) = serde_json::from_value::<HostedConfig>(value) {
            settings.set_group_send_key(secrecy::SecretString::from("a".repeat(32)));
            assert!(Hosted::open(settings).await.is_err());
        }
    }
}

impl Server {
    fn body(&self, n: u32) -> Value {
        let now = crate::identity::unix_now().unwrap();
        json!({"operation_id":format!("{now}-{n:032x}"),
            "expected_generation":self.generation.id(),"expected_revision":1,
            "expected_telegram_user_id":"101","group_ref":"supergroup:42",
            "reply_to_message_id":812,"text":"  sentinel-private-draft 🎈  "})
    }

    fn post(&self, token: &str, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/v1/group-sends", self.base))
            .bearer_auth(token)
            .json(body)
    }

    fn status(&self, token: &str, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .get(format!(
                "{}/v1/group-sends/{}",
                self.base,
                body["operation_id"].as_str().unwrap()
            ))
            .bearer_auth(token)
    }

    async fn grant(&self, revision: u64, groups: &[&str]) {
        self.grant_client("writer", revision, groups).await;
    }

    async fn grant_client(&self, client: &str, revision: u64, groups: &[&str]) {
        let _guard = self.hosted.transition.lock().await;
        self.hosted
            .store
            .replace_group_send_grant(
                &self.generation,
                client,
                crate::contracts::ReplaceGroupSendGrant {
                    generation: self.generation.id().into(),
                    expected_revision: revision,
                    group_refs: groups.iter().map(|s| s.to_string()).collect(),
                },
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn group_send_policy_precedes_reservation_lease_and_charge() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let request = server.body(1);
    assert_eq!(
        server.post(&token, &request).send().await.unwrap().status(),
        403
    );
    server.grant(0, &["supergroup:42"]).await;
    for (field, value, want) in [
        ("extra", json!(true), 400),
        ("expected_generation", json!("old"), 409),
        ("expected_revision", json!(2), 409),
        ("expected_telegram_user_id", json!("102"), 409),
        ("expected_telegram_user_id", json!("0101"), 400),
        ("group_ref", json!("chat:42"), 400),
        ("group_ref", json!("supergroup:7"), 403),
        ("reply_to_message_id", Value::Null, 400),
        ("reply_to_message_id", json!(-1), 400),
        ("reply_to_message_id", json!(2147483648_i64), 400),
        ("text", json!("   "), 400),
        ("text", json!("🎈".repeat(2049)), 400),
        ("operation_id", json!("bogus"), 400),
    ] {
        let mut body = request.clone();
        body[field] = value;
        let response = server.post(&token, &body).send().await.unwrap();
        assert_eq!(response.status(), want, "{field}");
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response.text().await.unwrap().contains("sentinel-"));
    }
    assert_eq!(
        server
            .status(&token, &request)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        server
            .hosted
            .lease_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(server.hosted.send_fixture.get().unwrap().dispatches(), 0);
}

#[tokio::test]
async fn group_send_disabled_and_suspended_never_inherit_broad_grants() {
    let issuer = Issuer::start().await;
    for disabled in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut settings = config(root.path());
        if disabled {
            settings["sending_enabled"] = json!(false);
        } else {
            settings["group_text_clients"]["writer"] = json!([]);
        }
        let server = Server::start(&issuer, settings).await;
        server.grant(0, &["supergroup:42"]).await;
        let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
        let old = issuer.send_token("same-user", "writer");
        assert_eq!(
            server
                .post(&token, &server.body(1))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            server
                .http
                .post(format!("{}/v1/messages/send", server.base))
                .bearer_auth(old)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let discovery = server
            .http
            .get(format!(
                "{}/.well-known/oauth-protected-resource/v1",
                server.base
            ))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(
            !discovery["scopes_supported"]
                .as_array()
                .unwrap()
                .contains(&json!(SCOPE))
        );
        assert_eq!(
            server
                .hosted
                .lease_attempts
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
}

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::client_fixture::PersonalSendFixture;
use telegram_core::telegram::types::sending::{SendFailure, SendFailureKind};
use tokio::sync::Notify;

#[derive(Default)]
struct Transport {
    peer_invalid: bool,
    participant_reads: AtomicUsize,
    preparing: Notify,
    release: Notify,
    enqueued: Notify,
    ack: Notify,
    pause_before: AtomicBool,
    pause_after: AtomicBool,
    calls: AtomicUsize,
    failure: std::sync::Mutex<Option<SendFailure>>,
}

impl Transport {
    fn with_lookup_failure(peer_invalid: bool) -> Arc<Self> {
        Arc::new(Self {
            peer_invalid,
            ..Self::default()
        })
    }

    fn check_reads(&self) {
        assert_eq!(
            self.participant_reads.load(Ordering::Relaxed),
            usize::from(self.peer_invalid)
        );
    }

    async fn pause_preparation(&self) {
        if self.pause_before.load(Ordering::Acquire) {
            self.preparing.notify_one();
            self.release.notified().await;
        }
    }
}

#[async_trait::async_trait]
impl PersonalSendFixture for Transport {
    fn peer_invalid_at_lookup(&self) -> bool {
        self.peer_invalid
    }
    async fn reading_participant(&self) {
        self.participant_reads.fetch_add(1, Ordering::Relaxed);
        self.pause_preparation().await;
    }
    async fn before_gate(&self) {
        if !self.peer_invalid {
            self.pause_preparation().await;
        }
    }
    async fn submit(&self) -> Result<(), SendFailure> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.enqueued.notify_one();
        if self.pause_after.load(Ordering::Acquire) {
            self.ack.notified().await;
        }
        match *self.failure.lock().unwrap() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Server {
    async fn stop(self) {
        let weak = Arc::downgrade(&self.hosted);
        drop(self);
        tokio::time::timeout(Duration::from_secs(4), async {
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("drain");
    }

    async fn seed(&self, transport: Arc<Transport>) -> tempfile::TempDir {
        use telegram_core::operations::{AccountLimits, AccountOperations};
        let (mut client, _runner, root) = telegram_core::telegram::client::stalled_client().await;
        client.set_personal_send_fixture(transport);
        let client = Arc::new(client);
        self.hosted
            .seed_account(self.generation.clone(), |limiter| {
                limiter.refund(self.hosted.config.rate_limiting.max_tokens);
                let (streams, _) = telegram_core::streams::test_support::account_streams(
                    client.clone(),
                    limiter.clone(),
                    self.hosted.config.events.stream_limits(),
                    Arc::clone(&self.hosted.streams),
                );
                let operations =
                    AccountOperations::new(Arc::clone(&client), limiter, AccountLimits::default());
                crate::service::accounts::ActiveAccount {
                    client,
                    operations,
                    streams,
                    capture: None,
                }
            })
            .await
            .unwrap();
        root
    }
}

async fn barrier(event: &Notify) {
    tokio::time::timeout(Duration::from_secs(4), event.notified())
        .await
        .expect("transport barrier");
}

#[tokio::test]
async fn group_send_revocation_wins_before_first_poll() {
    for (unlink, peer_invalid) in [(false, false), (true, false), (false, true), (true, true)] {
        let issuer = Issuer::start().await;
        let root = tempfile::tempdir().unwrap();
        let server = Server::start(&issuer, config(root.path())).await;
        let transport = Transport::with_lookup_failure(peer_invalid);
        let _session = server.seed(Arc::clone(&transport)).await;
        server.grant(0, &["supergroup:42"]).await;
        transport.pause_before.store(true, Ordering::Release);
        let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
        let body = server.body(1);
        let sending = tokio::spawn(server.post(&token, &body).send());
        barrier(&transport.preparing).await;
        transport.check_reads();
        if unlink {
            let _guard = server.hosted.transition.lock().await;
            server
                .hosted
                .store
                .retire(
                    issuer.read_verifier().issuer(),
                    "same-user",
                    crate::identity::unix_now().unwrap(),
                )
                .await
                .unwrap();
        } else {
            server.grant(1, &[]).await;
        }
        transport.release.notify_one();
        let result = sending.await.unwrap().unwrap();
        assert_eq!(result.status(), 403);
        assert_eq!(
            result.json::<Value>().await.unwrap()["error"]["delivery"],
            "not_sent"
        );
        assert_eq!(transport.calls.load(Ordering::Relaxed), 0);
        assert!(
            server
                .status(&token, &body)
                .send()
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
    }
}

#[tokio::test]
async fn group_send_accepted_but_http_response_lost() {
    for peer_invalid in [false, true] {
        lost_response(peer_invalid).await;
    }
}

async fn lost_response(peer_invalid: bool) {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Transport::with_lookup_failure(peer_invalid);
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(1);
    transport.pause_after.store(true, Ordering::Release);
    let sending = tokio::spawn(server.post(&token, &body).send());
    barrier(&transport.enqueued).await;
    sending.abort();
    let _ = sending.await;
    let duplicate = server.post(&token, &body).send().await.unwrap();
    assert_eq!(duplicate.status(), 202);
    assert_eq!(duplicate.headers()["retry-after"], "1");
    assert_eq!(
        duplicate.json::<Value>().await.unwrap(),
        json!({"operation_id":body["operation_id"],"delivery":"pending"})
    );
    let mut changed = body.clone();
    changed["text"] = json!("changed draft");
    assert_eq!(
        server.post(&token, &changed).send().await.unwrap().status(),
        409
    );
    transport.ack.notify_one();
    let receipt = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let response = server.status(&token, &body).send().await.unwrap();
            if response.status() != 202 {
                assert_eq!(response.status(), 200);
                break response.json::<Value>().await.unwrap();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        receipt,
        json!({"operation_id":body["operation_id"],"delivery":"sent","group_ref":"supergroup:42","message_id":813,"reply_to_message_id":812,"date":"2026-12-27T00:00:01Z"})
    );
    assert_eq!(
        server
            .post(&token, &body)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
    transport.check_reads();
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 1);
    server.stop().await;
    let restarted = Server::start(&issuer, config(root.path())).await;
    assert_eq!(
        restarted
            .status(&token, &body)
            .send()
            .await
            .expect("status")
            .json::<Value>()
            .await
            .expect("receipt"),
        receipt
    );
    assert_eq!(
        restarted
            .post(&token, &body)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(restarted.hosted.lease_attempts.load(Ordering::Relaxed), 0);
    restarted.grant(1, &[]).await;
    assert_eq!(
        restarted
            .status(&token, &body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn group_send_private_receipt_is_scoped_to_the_original_client_and_generation() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().expect("root");
    let mut cfg = config(root.path());
    cfg["group_text_clients"]["other"] = json!(["supergroup:42"]);
    let server = Server::start(&issuer, cfg.clone()).await;
    let transport = Transport::with_lookup_failure(true);
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let other = issuer.direct_token(Audience::Api, "other", SCOPE);
    let body = server.body(10);
    assert_eq!(
        server
            .post(&token, &body)
            .send()
            .await
            .expect("send")
            .status(),
        200
    );
    transport.check_reads();
    assert_eq!(
        server
            .post(&other, &body)
            .send()
            .await
            .expect("no grant")
            .status(),
        403
    );
    server.grant_client("other", 0, &["supergroup:42"]).await;
    assert_eq!(
        server
            .status(&other, &body)
            .send()
            .await
            .expect("other client")
            .status(),
        404
    );
    {
        let _guard = server.hosted.transition.lock().await;
        server
            .hosted
            .store
            .retire(
                issuer.read_verifier().issuer(),
                "same-user",
                crate::identity::unix_now().expect("now"),
            )
            .await
            .expect("unlink");
    }
    server.stop().await;
    let relinked = Server::start(&issuer, cfg).await;
    relinked.grant(0, &["supergroup:42"]).await;
    assert_eq!(
        relinked
            .status(&token, &body)
            .send()
            .await
            .expect("new generation")
            .status(),
        404
    );
    assert_eq!(
        relinked
            .post(&token, &body)
            .send()
            .await
            .expect("old generation")
            .status(),
        409
    );
    assert_eq!(relinked.hosted.lease_attempts.load(Ordering::Relaxed), 0);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_private_interruption_survives_restart_without_resubmission() {
    for after in [false, true] {
        let issuer = Issuer::start().await;
        let root = tempfile::tempdir().expect("root");
        let server = Server::start(&issuer, config(root.path())).await;
        let transport = Transport::with_lookup_failure(true);
        transport.pause_before.store(!after, Ordering::Release);
        transport.pause_after.store(after, Ordering::Release);
        let _session = server.seed(Arc::clone(&transport)).await;
        server.grant(0, &["supergroup:42"]).await;
        let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
        let body = server.body(9);
        let sending = tokio::spawn(server.post(&token, &body).send());
        barrier(if after {
            &transport.enqueued
        } else {
            &transport.preparing
        })
        .await;
        transport.check_reads();
        assert_eq!(
            server
                .post(&token, &body)
                .send()
                .await
                .expect("pending")
                .status(),
            202
        );
        server.hosted.begin_draining();
        let _ = sending.await;
        server.stop().await;

        let restarted = Server::start(&issuer, config(root.path())).await;
        for request in [
            restarted.status(&token, &body),
            restarted.post(&token, &body),
        ] {
            let response = request.send().await.expect("recovery");
            assert_eq!(response.status(), 503);
            let stored = response.json::<Value>().await.expect("stored outcome");
            assert_eq!(stored["operation_id"], body["operation_id"]);
            if after {
                assert_eq!(stored["error"]["code"], "delivery_unknown");
                assert_eq!(stored["error"]["delivery"], "unknown");
                assert_eq!(stored["error"]["retryable"], false);
            } else {
                assert_eq!(stored["error"]["delivery"], "not_sent");
            }
        }
        assert_eq!(transport.calls.load(Ordering::Relaxed), usize::from(after));
        assert_eq!(restarted.hosted.lease_attempts.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn group_send_refusals_and_unknown_are_replayed_verbatim() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    for (n, (kind, status, code)) in [
        (SendFailureKind::DeliveryUnknown, 503, "delivery_unknown"),
        (SendFailureKind::RateLimited, 429, "rate_limited"),
        (SendFailureKind::Unauthenticated, 401, "unauthenticated"),
        (SendFailureKind::SendForbidden, 403, "send_forbidden"),
        (
            SendFailureKind::InvalidReplyTarget,
            400,
            "invalid_reply_target",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let body = server.body(n as u32);
        *transport.failure.lock().unwrap() = Some(SendFailure::not_sent(kind, Some(11)));
        let mut expected = json!({"operation_id":body["operation_id"],"error":{"code":code,"delivery":if status==503{"unknown"}else{"not_sent"},"retryable":status==429}});
        if status == 429 {
            expected["error"]["retry_after_seconds"] = json!(11);
        }
        for request in [
            server.post(&token, &body),
            server.status(&token, &body),
            server.post(&token, &body),
        ] {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), status, "{code}");
            if status == 429 {
                assert_eq!(response.headers()["retry-after"], "11");
            }
            if status == 401 {
                assert!(response.headers().contains_key("www-authenticate"));
            }
            assert_eq!(response.json::<Value>().await.unwrap(), expected);
        }
        assert_eq!(transport.calls.load(Ordering::Relaxed), n + 1);
    }
}

#[tokio::test]
async fn group_send_failed_marker_never_submits_or_strands_a_reservation() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    server
        .hosted
        .store
        .db
        .lock()
        .await
        .execute_batch(
            "CREATE TEMP TRIGGER fail_dispatch BEFORE UPDATE ON group_send_operations
         WHEN NEW.state='dispatching' BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
        .await
        .unwrap();
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(99);
    for call in [server.post(&token, &body), server.status(&token, &body)] {
        let response = call.send().await.unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["delivery"],
            "not_sent"
        );
    }
    assert_eq!(transport.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn group_send_reservation_blocks_bad_credentials_without_migrating_reader() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    for reserved in ["browser-client", "mcp-gateway"] {
        let mut cfg = config(root.path());
        cfg["registered_clients"] = json!([reserved]);
        cfg["group_text_clients"] = json!({(reserved):[]});
        assert!(matches!(
            crate::service::hosted_router(
                issuer.read_verifier(),
                browser_config(),
                serde_json::from_value(cfg).unwrap()
            )
            .await,
            Err(crate::contracts::ErrorCode::InvalidRequest)
        ));
    }
    let cfg = serde_json::from_value(config(root.path())).unwrap();
    assert!(Hosted::open(cfg).await.is_err());
    assert!(!root.path().join("accounts.db").exists());
    let raw = serde_json::to_string(&config(root.path()))
        .unwrap()
        .replace(
            r#""writer":["supergroup:42"]"#,
            r#""writer":[],"writer":["supergroup:42"]"#,
        );
    assert!(serde_json::from_str::<HostedConfig>(&raw).is_err());
}

#[tokio::test]
async fn group_send_deadline_shutdown_and_disconnect_bound_both_sides_of_enqueue() {
    for after in [false, true] {
        for cause in ["shutdown", "timeout", "credential", "disconnect", "revoke"] {
            if !after && cause == "revoke" {
                continue;
            }
            let issuer = Issuer::start().await;
            let root = tempfile::tempdir().unwrap();
            let mut cfg = config(root.path());
            if cause == "timeout" {
                cfg["request_seconds"] = json!(3);
            }
            let server = Server::start(&issuer, cfg).await;
            let transport = Arc::new(Transport::default());
            let _session = server.seed(Arc::clone(&transport)).await;
            server.grant(0, &["supergroup:42"]).await;
            transport.pause_before.store(!after, Ordering::Release);
            transport.pause_after.store(after, Ordering::Release);
            let token = if cause == "credential" {
                issuer.group_token(
                    "writer",
                    SCOPE,
                    json!({"exp":crate::identity::unix_now().unwrap()+3}),
                )
            } else {
                issuer.direct_token(Audience::Api, "writer", SCOPE)
            };
            let body = server.body(7);
            let sending = tokio::spawn(server.post(&token, &body).send());
            barrier(if after {
                &transport.enqueued
            } else {
                &transport.preparing
            })
            .await;
            match cause {
                "shutdown" => {
                    server.hosted.begin_draining();
                }
                "disconnect" => {
                    sending.abort();
                    transport.ack.notify_one();
                }
                "revoke" => {
                    server.grant(1, &[]).await;
                    transport.ack.notify_one();
                }
                _ => {
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(4)).await;
                    tokio::time::resume();
                }
            }
            let _ = sending.await;
            let ledger = server.hosted.group_sends.as_ref().unwrap();
            let verifier = issuer.read_verifier();
            let owner = super::Owner {
                issuer: verifier.issuer(),
                subject: "same-user",
                client: "writer",
            };
            let outcome = tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let (_, result) = ledger
                        .lookup(
                            owner,
                            server.generation.id(),
                            body["operation_id"].as_str().unwrap(),
                        )
                        .await
                        .unwrap();
                    if result != super::Outcome::Pending {
                        return result;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("unsettled {cause} after={after}"));
            assert_eq!(
                transport.calls.load(Ordering::Relaxed),
                usize::from(after),
                "{cause}"
            );
            if !after {
                assert!(matches!(outcome, super::Outcome::NotSent { .. }), "{cause}");
            } else if matches!(cause, "disconnect" | "revoke") {
                assert!(matches!(outcome, super::Outcome::Sent(_)), "{cause}");
            } else {
                assert_eq!(outcome, super::Outcome::Unknown, "{cause}");
            }
        }
    }
}

#[tokio::test]
async fn group_send_mixed_workload_preserves_observer_cursors_and_rejects_saturation() {
    use crate::contracts::groups::{Change, GapReason};
    use crate::service::group_journal::{PageResult, PendingChange};
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg["group_send_generation_limit"] = json!(1);
    let server = Server::start(&issuer, cfg).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let mut body = server.body(1);
    body.as_object_mut().unwrap().remove("reply_to_message_id");
    let journal = server.hosted.groups.journal().unwrap();
    let group = "supergroup:42";
    journal.enable("observer", group, 1).await.unwrap();
    journal
        .append(
            "observer",
            group,
            vec![PendingChange {
                source: None,
                change: Change::Gap {
                    reason: GapReason::UpstreamDisconnect,
                },
            }],
        )
        .await
        .unwrap();
    let replay = || journal.page("observer", "reader", group, None, 10);
    let PageResult::Page(before) = replay().await.unwrap() else {
        panic!("missing page")
    };
    assert_eq!(before.entries.len(), 1);
    let permits = server
        .hosted
        .group_workers
        .acquire_many(server.hosted.config.max_in_flight as u32)
        .await
        .unwrap();
    let busy = server.post(&token, &body).send().await.unwrap();
    assert_eq!(busy.status(), 429);
    assert_eq!(busy.headers()["retry-after"], "1");
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 0);
    drop(permits);
    transport.pause_after.store(true, Ordering::Release);
    let sending = tokio::spawn(server.post(&token, &body).send());
    barrier(&transport.enqueued).await;
    let PageResult::Page(during) = replay().await.unwrap() else {
        panic!("missing page")
    };
    assert!(during == before);
    transport.ack.notify_one();
    let result = sending.await.unwrap().unwrap();
    assert_eq!(result.status(), 200);
    assert!(
        result
            .json::<Value>()
            .await
            .unwrap()
            .get("reply_to_message_id")
            .is_none()
    );
    assert_eq!(
        server
            .post(&token, &server.body(2))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        server.post(&token, &body).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        server
            .hosted
            .store
            .recordings(&server.generation)
            .await
            .unwrap()
            .revision,
        0
    );
    assert!(
        server
            .hosted
            .store
            .recording_accounts("")
            .await
            .unwrap()
            .is_empty()
    );
    let PageResult::Page(after) = replay().await.unwrap() else {
        panic!("missing page")
    };
    assert!(after == before);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_programmatic_configuration_validates_targets_at_startup() {
    let root = tempfile::tempdir().unwrap();
    let mut settings: HostedConfig = serde_json::from_value(config(root.path())).unwrap();
    settings.set_group_send_key(secrecy::SecretString::from("a".repeat(32)));
    settings
        .group_text_clients
        .get_mut("writer")
        .unwrap()
        .insert("chat:42".into());
    assert!(Hosted::open(settings).await.is_err());
}

#[tokio::test]
async fn group_send_denies_receipt_to_a_revoked_caller_after_enqueue() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    transport.pause_after.store(true, Ordering::Release);
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(9);
    let sending = tokio::spawn(server.post(&token, &body).send());
    barrier(&transport.enqueued).await;
    server.grant(1, &[]).await;
    transport.ack.notify_one();
    let result = sending.await.unwrap().unwrap();
    assert_eq!(result.status(), 403);
    assert!(!result.text().await.unwrap().contains("message_id"));
    server.grant(2, &["supergroup:42"]).await;
    let receipt = server
        .status(&token, &body)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(receipt["delivery"], "sent");
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_replay_only_requires_continued_access_to_the_original_group() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg["group_text_clients"]["writer"] = json!(["supergroup:42", "supergroup:43"]);
    let server = Server::start(&issuer, cfg).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42", "supergroup:43"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(7);
    let sent = server
        .post(&token, &body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    server.grant(1, &["supergroup:42"]).await;
    let replay = server.post(&token, &body).send().await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), sent);
    assert_eq!(
        server
            .post(&token, &server.body(8))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let mut changed = body.clone();
    changed["expected_revision"] = json!(2);
    assert_eq!(
        server.post(&token, &changed).send().await.unwrap().status(),
        409
    );
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_pending_replay_needs_no_worker_capacity() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(7);
    let _permits = server
        .hosted
        .group_workers
        .acquire_many(server.hosted.config.max_in_flight as u32 - 1)
        .await
        .unwrap();
    transport.pause_after.store(true, Ordering::Release);
    let sending = tokio::spawn(server.post(&token, &body).send());
    barrier(&transport.enqueued).await;
    assert_eq!(
        server.post(&token, &body).send().await.unwrap().status(),
        202
    );
    assert_eq!(
        server
            .post(&token, &server.body(8))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    transport.ack.notify_one();
    assert_eq!(sending.await.unwrap().unwrap().status(), 200);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_cold_lease_capacity_refusal_is_durable_and_warm_owner_can_send() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg["max_accounts"] = json!(1);
    let server = Server::start(&issuer, cfg).await;
    let transport = Transport::with_lookup_failure(true);
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let verifier = issuer.read_verifier();
    let other = server
        .hosted
        .store
        .start(verifier.issuer(), "cold-owner")
        .await
        .unwrap();
    server.hosted.store.activate(&other, 102).await.unwrap();
    server
        .hosted
        .store
        .replace_group_send_grant(
            &other,
            "writer",
            crate::contracts::ReplaceGroupSendGrant {
                generation: other.id().into(),
                expected_revision: 0,
                group_refs: vec!["supergroup:42".into()],
            },
        )
        .await
        .unwrap();
    let cold = issuer.group_token("writer", SCOPE, json!({"stable_sub":"cold-owner"}));
    let warm = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let body = server.body(12);
    let mut first = body.clone();
    first["expected_telegram_user_id"] = json!("102");
    first["expected_generation"] = json!(other.id());
    for req in [
        server.post(&cold, &first),
        server.post(&cold, &first),
        server.status(&cold, &first),
    ] {
        let refusal = req.send().await.unwrap();
        assert_eq!(refusal.status(), 429);
        let failure = refusal.json::<Value>().await.unwrap();
        assert_eq!(failure["error"]["code"], "send_capacity_reached");
        assert_eq!(failure["error"]["delivery"], "not_sent");
    }
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(
        server.status(&warm, &body).send().await.unwrap().status(),
        404
    );
    assert_eq!(
        server.post(&warm, &body).send().await.unwrap().status(),
        200
    );
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 2);
    transport.check_reads();
    let foreign = server
        .status(&cold, &body)
        .send()
        .await
        .expect("other account");
    assert_eq!(foreign.status(), 429);
    assert_eq!(
        foreign.json::<Value>().await.expect("own refusal")["error"]["code"],
        "send_capacity_reached"
    );
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn group_send_mutations_require_named_json_fields() {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&issuer, config(root.path())).await;
    let transport = Arc::new(Transport::default());
    let _session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &["supergroup:42"]).await;
    let token = issuer.direct_token(Audience::Api, "writer", SCOPE);
    let request = server.body(10);
    let positional = json!([
        request["operation_id"],
        server.generation.id(),
        1,
        "101",
        "supergroup:42",
        812,
        "sentinel-private-draft"
    ]);
    let response = server.post(&token, &positional).send().await.unwrap();
    assert_eq!(response.status(), 400);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 0);
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 0);
}

#[path = "native_tests.rs"]
mod native;
