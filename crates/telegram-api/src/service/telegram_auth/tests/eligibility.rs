use super::*;
use crate::service::AccountGeneration;
use crate::service::accounts::ActiveAccount;
use std::sync::atomic::{AtomicI64, Ordering};
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::metadata_fixture::{GroupProbeGate, MetadataFixture};
use telegram_core::telegram::client::stalled_client;
use telegram_core::test_helpers::raw_tl_channel;

const PATH: &str = "writer-eligibility";
mod memberships;

fn required() -> Value {
    json!({"status":"connection_required","group_refs":[],"complete":false})
}

#[tokio::test]
async fn eligibility_is_private_and_never_selects_an_account_by_id_alone() {
    let server = Server::new(true).await;
    let request = json!({"telegram_user_id":"101","session_binding":fresh()});
    let post = || server.backend(PATH).json(&request);
    for headers in [
        post().header("Origin", ORIGIN),
        post().header("Cookie", "browser=owner"),
        post().header("Authorization", "Bearer browser"),
        server
            .http
            .post(format!("{}/v1/telegram/{PATH}", server.url))
            .basic_auth("app", Some(OTHER))
            .json(&request),
    ] {
        let response = headers.send().await.unwrap();
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.headers()["www-authenticate"],
            "Basic realm=\"telegram-backend\""
        );
    }
    assert_eq!(
        server
            .backend("writer-eligibility?group_ref=supergroup:42")
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    for invalid in [
        json!({"telegram_user_id":"01","session_binding":fresh()}),
        json!({"telegram_user_id":"0","session_binding":fresh()}),
        json!({"telegram_user_id":101,"session_binding":fresh()}),
        json!({"telegram_user_id":"101","session_binding":null}),
        json!({"telegram_user_id":"101","session_binding":"short"}),
        json!({"telegram_user_id":"101","session_binding":fresh(),"group_refs":["supergroup:99"]}),
        json!({"telegram_user_id":"101","session_binding":fresh(),"client_id":"other"}),
        json!({"telegram_user_id":"101","session_binding":fresh(),"membership_dialog_discovery":true}),
        json!(["101", fresh()]),
    ] {
        assert_eq!(
            server
                .backend(PATH)
                .json(&invalid)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(body(post().send().await.unwrap()).await, required());
    assert_eq!(
        body(
            server
                .backend(PATH)
                .json(&json!({"telegram_user_id":"101"}))
                .send()
                .await
                .unwrap()
        )
        .await,
        required()
    );
    let disabled = Server::new(false).await;
    assert_eq!(
        disabled
            .backend(PATH)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}

struct Fixture {
    server: Server,
    generation: AccountGeneration,
    binding: String,
    owner: Arc<AtomicI64>,
    gate: Arc<GroupProbeGate>,
    _sender: Box<dyn Send>,
    _session: tempfile::TempDir,
}

async fn connect(hosted: &Hosted) -> (AccountGeneration, String) {
    let store = &hosted.store;
    let pending = store.start_direct().await.expect("start");
    store
        .begin_verification(&pending, unix_now().unwrap())
        .await
        .expect("verify");
    let generation = store
        .activate_direct(&pending, 101, None)
        .await
        .expect("activate");
    let binding = success(tokens::bind_session(hosted, "app", generation.id()).await);
    (generation, binding)
}

impl Fixture {
    async fn start(groups: &[&str], memberships: &[(i64, bool)], tokens: u32) -> Self {
        Self::configured(groups, memberships, tokens, None, |_| {}).await
    }

    async fn configured(
        groups: &[&str],
        memberships: &[(i64, bool)],
        tokens: u32,
        usernames: Option<Value>,
        adjust: impl FnOnce(&mut MetadataFixture),
    ) -> Self {
        Self::with_discovery(groups, memberships, tokens, usernames, false, adjust).await
    }

    async fn with_discovery(
        groups: &[&str],
        memberships: &[(i64, bool)],
        tokens: u32,
        usernames: Option<Value>,
        discovery: bool,
        adjust: impl FnOnce(&mut MetadataFixture),
    ) -> Self {
        Self::with_options(
            groups,
            memberships,
            tokens,
            usernames,
            DiscoveryOptions {
                enabled: discovery,
                ..DiscoveryOptions::default()
            },
            adjust,
        )
        .await
    }

    async fn with_options(
        groups: &[&str],
        memberships: &[(i64, bool)],
        tokens: u32,
        usernames: Option<Value>,
        discovery: DiscoveryOptions,
        adjust: impl FnOnce(&mut MetadataFixture),
    ) -> Self {
        let server = Server::configured(
            true,
            |_, _| panic!("must not start a login"),
            groups,
            &["supergroup:42"],
            usernames,
            None,
            discovery,
        )
        .await;
        let hosted = success(server.state.hosted());
        let (generation, binding) = connect(hosted).await;
        let owner = Arc::new(AtomicI64::new(101));
        let gate = Arc::new(GroupProbeGate::default());
        let (mut client, sender, session) = stalled_client().await;
        let mut observations = MetadataFixture {
            personal_id: Some(Arc::clone(&owner)),
            group_probe: Some(Arc::clone(&gate)),
            dialogs: memberships
                .iter()
                .map(|&(id, joined)| {
                    let mut row = raw_tl_channel(id, "private title", None);
                    row.broadcast = false;
                    row.megagroup = true;
                    row.left = !joined;
                    row.into()
                })
                .collect(),
            ..MetadataFixture::default()
        };
        adjust(&mut observations);
        client.set_metadata_fixture(observations);
        let client = Arc::new(client);
        hosted
            .seed_account(generation.clone(), |limiter| {
                limiter.refund(tokens);
                let (streams, _) = telegram_core::streams::test_support::account_streams(
                    Arc::clone(&client) as Arc<_>,
                    Arc::clone(&limiter) as Arc<_>,
                    hosted.config.events.stream_limits(),
                    Arc::clone(&hosted.streams),
                );
                let operations =
                    AccountOperations::new(Arc::clone(&client), limiter, AccountLimits::default());
                ActiveAccount {
                    client,
                    operations,
                    streams,
                    capture: None,
                }
            })
            .await
            .expect("seed account");
        Self {
            server,
            generation,
            binding,
            owner,
            gate,
            _sender: Box::new(sender),
            _session: session,
        }
    }

    fn request(&self) -> RequestBuilder {
        self.server
            .backend(PATH)
            .json(&json!({"telegram_user_id":"101","session_binding":self.binding}))
    }

    async fn check(&self) -> Value {
        body(self.request().send().await.unwrap()).await
    }
}

const BOTH: &[&str] = &["supergroup:43", "supergroup:42"];

#[tokio::test]
async fn eligibility_reports_only_proven_matches_without_granting_anything() {
    for (memberships, status, refs, complete) in [
        (&[(42, false), (43, false)][..], "none", vec![], true),
        (
            &[(42, false), (43, true)],
            "eligible",
            vec!["supergroup:43"],
            true,
        ),
        (
            &[(43, true), (42, true)],
            "eligible",
            vec!["supergroup:42", "supergroup:43"],
            true,
        ),
        (&[(42, true)], "eligible", vec!["supergroup:42"], false),
        (&[(42, false)], "unknown", vec![], false),
        (&[], "unknown", vec![], false),
    ] {
        let f = Fixture::start(BOTH, memberships, 4).await;
        assert_eq!(
            f.check().await,
            json!({"status":status,"group_refs":refs,"complete":complete})
        );
        let hosted = success(f.server.state.hosted());
        let db = hosted.store.db.lock().await;
        let mut rows = db
            .query(
                "SELECT (SELECT count(*) FROM group_send_grants) +
            (SELECT count(*) FROM native_writers) + (SELECT count(*) FROM group_send_operations),
            (SELECT count(*) FROM native_login), (SELECT count(*) FROM generations)",
                (),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(
            (
                row.get::<i64>(0).unwrap(),
                row.get::<i64>(1).unwrap(),
                row.get::<i64>(2).unwrap()
            ),
            (0, 1, 1)
        );
        let memory = success(success(f.server.state.direct()).memory());
        assert!(memory.requests.is_empty() && memory.codes.is_empty());
    }
}

#[tokio::test]
async fn eligibility_scopes_probes_to_the_bound_client_owner_and_deployment_ceiling() {
    // Only 42 is in both sets. Three tokens cover exactly two self checks and that group.
    let f = Fixture::start(
        &["supergroup:42", "supergroup:99"],
        &[(42, true), (43, true), (99, true)],
        3,
    )
    .await;
    let other = f
        .server
        .http
        .post(format!("{}/v1/telegram/{PATH}", f.server.url))
        .basic_auth("other", Some(OTHER))
        .json(&json!({"telegram_user_id":"101","session_binding":f.binding}));
    for request in [
        other,
        f.server
            .backend(PATH)
            .json(&json!({"telegram_user_id":"202","session_binding":f.binding})),
        f.server
            .backend(PATH)
            .json(&json!({"telegram_user_id":"101","session_binding":fresh()})),
        f.server
            .backend(PATH)
            .json(&json!({"telegram_user_id":"101"})),
    ] {
        assert_eq!(body(request.send().await.unwrap()).await, required());
    }
    assert_eq!(
        f.check().await,
        json!({"status":"eligible","group_refs":["supergroup:42"],"complete":true})
    );
}

#[tokio::test]
async fn eligibility_refuses_mismatched_self_and_preserves_the_binding() {
    let f = Fixture::start(BOTH, &[(42, true), (43, false)], 5).await;
    f.owner.store(202, Ordering::SeqCst);
    assert_eq!(f.check().await, required());
    f.owner.store(101, Ordering::SeqCst);
    assert_eq!(f.check().await["status"], "eligible");
}

#[tokio::test]
async fn eligibility_rate_limit_does_not_repeatedly_spend_the_start_of_a_batch() {
    let f = Fixture::start(BOTH, &[(42, true), (43, true)], 2).await;
    let response = f.request().send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert!(response.headers().contains_key("retry-after"));
    let result = response.json::<Value>().await.unwrap();
    assert_eq!(result["error"]["code"], "rate_limited");
    assert!(result.get("group_refs").is_none());
    let lease = success(f.server.state.hosted()).recording_lease(&f.generation);
    let lease = success(lease);
    assert!(lease.limiter().available_tokens() >= 2.0);
    lease.limiter().refund(2);
    assert_eq!(f.check().await["status"], "eligible");
}

#[tokio::test]
async fn eligibility_times_out_without_losing_the_binding_or_reporting_none() {
    let f = Fixture::start(BOTH, &[(42, true), (43, false)], 8).await;
    f.gate.arm();
    let pending = tokio::spawn(f.request().send());
    tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
        .await
        .expect("probe");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    let response = pending.await.unwrap().unwrap();
    assert_eq!(response.status(), 504);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":{"code":"timeout"}})
    );
    assert_eq!(f.check().await["status"], "eligible");
}

#[tokio::test]
async fn eligibility_rejects_revoked_login_and_disabled_client() {
    let f = Fixture::start(&["supergroup:43"], &[(43, true)], 3).await;
    let hosted = success(f.server.state.hosted());
    let disabled = f
        .server
        .http
        .post(format!("{}/v1/telegram/{PATH}", f.server.url))
        .basic_auth("other", Some(OTHER))
        .json(&json!({"telegram_user_id":"101","session_binding":f.binding}));
    assert_eq!(disabled.send().await.unwrap().status(), 403);
    // Session status has observed a definitive revocation without retiring the generation.
    let active =
        tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(false)).await;
    assert!(!success(active));
    assert_eq!(f.check().await, required());
    assert!(
        hosted
            .store
            .active(DIRECT_ISSUER, "101")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn eligibility_discards_evidence_if_identity_binding_or_generation_changes() {
    for change in ["identity", "binding", "unlink", "replace"] {
        let f = Fixture::start(BOTH, &[(42, true), (43, true)], 8).await;
        f.gate.arm();
        let request = f.request();
        let pending = tokio::spawn(async move { body(request.send().await.unwrap()).await });
        tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
            .await
            .expect("membership probe");
        let hosted = success(f.server.state.hosted());
        {
            let _transition = hosted
                .transition
                .try_lock()
                .expect("lookup cannot hold transition");
            match change {
                "identity" => f.owner.store(202, Ordering::SeqCst),
                "binding" => {
                    hosted
                        .store
                        .db
                        .lock()
                        .await
                        .execute(
                            "DELETE FROM native_login WHERE generation=?1",
                            [f.generation.id()],
                        )
                        .await
                        .unwrap();
                    let new = success(tokens::bind_session(hosted, "app", f.generation.id()).await);
                    assert_ne!(new, f.binding);
                }
                _ => {
                    hosted
                        .store
                        .retire(DIRECT_ISSUER, "101", unix_now().unwrap())
                        .await
                        .unwrap();
                    if change == "replace" {
                        connect(hosted).await;
                    }
                }
            }
        }
        f.gate.release.notify_one();
        assert_eq!(pending.await.unwrap(), required(), "{change}");
    }
}
