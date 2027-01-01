use super::*;

const CREATE: &str = "group-join-intents";
const STATUS: &str = "group-join-status";
const REVIEW: &str = "/v1/telegram/group-join-review";
const DECIDE: &str = "/v1/telegram/group-join-decision";
const GROUPS: &[&str] = &["supergroup:42", "supergroup:43"];

async fn server(joins: Option<Value>) -> Server {
    Server::options(
        true,
        |_, _| Box::pin(async { Ok(Box::new(Fake(101)) as Box<dyn Session>) }),
        GROUPS,
        &["supergroup:42"],
        Some(json!({"supergroup:42":"example_one","supergroup:43":"example_two"})),
        joins,
    )
    .await
}

fn operation() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    format!(
        "{}-{:032x}",
        unix_now().unwrap(),
        u128::from_be_bytes(bytes)
    )
}

fn request(binding: &str, groups: &[&str]) -> Value {
    json!({"telegram_user_id":"101","session_binding":binding,"operation_id":operation(),
        "group_refs":groups,"state":fresh(),"redirect_uri":CALLBACK})
}

#[tokio::test]
async fn join_routes_private_by_default_and_exact_selection_only() {
    let disabled = server(None).await;
    let intent = request(&fresh(), GROUPS);
    let status =
        json!({"telegram_user_id":"101","session_binding":fresh(),"operation_id":operation()});
    for (route, body) in [(CREATE, &intent), (STATUS, &status)] {
        assert_eq!(
            disabled
                .backend(route)
                .json(body)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        for (name, value) in [
            ("Origin", ORIGIN),
            ("Cookie", "session=browser"),
            ("Authorization", "Bearer example"),
        ] {
            let response = disabled
                .backend(route)
                .header(name, value)
                .json(body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 401);
            assert_eq!(
                response.headers()["www-authenticate"],
                "Basic realm=\"telegram-backend\""
            );
        }
    }
    let enabled = server(Some(json!([GROUPS[0]]))).await;
    for refs in [
        &[][..],
        &[GROUPS[0], GROUPS[0]],
        &["chat:42"],
        &["supergroup:042"],
    ] {
        assert_eq!(
            enabled
                .backend(CREATE)
                .json(&request(&fresh(), refs))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    let one = request(&fresh(), &GROUPS[..1]);
    for key in [
        "username",
        "invite",
        "approve",
        "confirmation",
        "generation",
        "client_id",
        "access_hash",
    ] {
        let mut bad = one.clone();
        bad[key] = json!("external");
        assert_eq!(
            enabled
                .backend(CREATE)
                .json(&bad)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        enabled
            .backend(CREATE)
            .json(&intent)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        enabled
            .backend(CREATE)
            .json(&one)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        enabled
            .backend("group-join-intents?x=1")
            .json(&one)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

use crate::service::accounts::ActiveAccount;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::metadata_fixture::{GroupProbeGate, MetadataFixture};
use telegram_core::telegram::client::{JoinResult, stalled_client};
use telegram_core::test_helpers::raw_tl_channel;

struct Fixture<'a> {
    browser: Browser<'a>,
    owner: Arc<AtomicI64>,
    gate: Arc<GroupProbeGate>,
    script: Arc<Mutex<VecDeque<JoinResult>>>,
    binding: String,
    _sender: Box<dyn Send>,
    _session: tempfile::TempDir,
}

impl<'a> Fixture<'a> {
    async fn new(
        server: &'a Server,
        results: &[JoinResult],
        adjust: impl FnOnce(&mut MetadataFixture),
    ) -> Self {
        let mut browser = server.start(None, "identity", true).await;
        browser.phone().await;
        body(
            browser
                .post("/v1/telegram/retain", json!({"replace":false}))
                .await,
        )
        .await;
        let code = browser.decision(json!({"approve":true})).await;
        let answer = body(
            browser
                .exchange(&code, &browser.verifier, CALLBACK, false)
                .send()
                .await
                .unwrap(),
        )
        .await;
        let binding = answer["session_binding"].as_str().unwrap().to_owned();
        let hosted = success(server.state.hosted());
        let generation = hosted
            .store
            .active(DIRECT_ISSUER, "101")
            .await
            .unwrap()
            .unwrap();
        let (mut client, sender, session) = stalled_client().await;
        let gate = Arc::new(GroupProbeGate::default());
        let owner = Arc::new(AtomicI64::new(101));
        let script = Arc::new(Mutex::new(VecDeque::from(results.to_vec())));
        let mut metadata = MetadataFixture {
            personal_id: Some(Arc::clone(&owner)),
            group_probe: Some(Arc::clone(&gate)),
            join_results: Some(Arc::clone(&script)),
            dialogs: [(42, "example_one"), (43, "example_two")]
                .into_iter()
                .map(|(id, name)| {
                    let mut c = raw_tl_channel(id, "Fixture Group", Some(name));
                    c.megagroup = true;
                    c.broadcast = false;
                    c.left = true;
                    c.join_request = id == 43;
                    c.access_hash = Some(7000 + id);
                    c.into()
                })
                .collect(),
            ..Default::default()
        };
        adjust(&mut metadata);
        client.set_metadata_fixture(metadata);
        let client = Arc::new(client);
        hosted
            .seed_account(generation, |limiter| {
                limiter.refund(60);
                let (streams, _) = telegram_core::streams::test_support::account_streams(
                    client.clone(),
                    limiter.clone(),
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
            .unwrap();
        Self {
            browser,
            owner,
            gate,
            script,
            binding,
            _sender: Box::new(sender),
            _session: session,
        }
    }

    async fn start(&self, groups: &[&str]) -> (Value, String) {
        let request = request(&self.binding, groups);
        let response = self
            .browser
            .server
            .backend(CREATE)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        let response = body(response).await;
        let token = response["authorization_url"]
            .as_str()
            .unwrap()
            .strip_prefix("https://api.example/account/join#")
            .unwrap()
            .to_owned();
        assert!(transactions::opaque(&token));
        assert!(response["expires_at"].as_u64().unwrap() <= unix_now().unwrap() + 300);
        (request, token)
    }
    fn status(&self, request: &Value) -> RequestBuilder {
        self.browser.server.backend(STATUS).json(&json!({
            "telegram_user_id":"101","session_binding":self.binding,"operation_id":request["operation_id"]
        }))
    }
    async fn review(&self, reference: &str) -> Value {
        body(self.browser.post(REVIEW, json!({"intent":reference})).await).await
    }
    fn decision(&self, view: &Value, approve: bool) -> RequestBuilder {
        self.browser
            .request(Method::POST, DECIDE)
            .json(&json!({"confirmation":view["confirmation"],"approve":approve}))
    }

    async fn no_rights(&self) {
        let db = success(self.browser.server.state.hosted())
            .store
            .db
            .lock()
            .await;
        let mut rows=db.query("SELECT (SELECT count(*) FROM native_writers)+(SELECT count(*) FROM group_send_operations)+(SELECT count(*) FROM group_send_grants)",()).await.unwrap();
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            0
        );
        assert!(
            success(success(self.browser.server.state.direct()).memory())
                .codes
                .is_empty()
        );
    }
}

#[tokio::test]
async fn join_intent_requires_bound_owner_exact_review_and_explicit_consent() {
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::PendingApproval], |_| {}).await;
    let (request, reference) = f.start(&GROUPS[1..]).await;
    let page = f.browser.get("/account/join").await;
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["cache-control"], "no-store");
    assert!(page.headers().contains_key("content-security-policy"));
    assert!(!page.text().await.unwrap().contains(&reference));
    assert_eq!(
        server
            .backend(CREATE)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let mut changed = request.clone();
    changed["state"] = json!(fresh());
    changed["group_refs"] = json!([GROUPS[0]]);
    assert_eq!(
        server
            .backend(CREATE)
            .json(&changed)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        server
            .backend(REVIEW.trim_start_matches("/v1/telegram/"))
            .json(&json!({"intent":reference}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let bad = f
        .browser
        .request(Method::POST, REVIEW)
        .header("x-csrf-token", fresh())
        .json(&json!({"intent":reference}));
    assert_eq!(bad.send().await.unwrap().status(), 403);
    let view = f.review(&reference).await;
    assert_eq!(
        view["groups"],
        json!([{"group_ref":"supergroup:43","username":"example_two","action":"request_approval","title":"Fixture Group"}])
    );
    assert_eq!(view["telegram_user_id"], "101");
    assert_eq!(view["client_id"], "app");
    assert!(!view.to_string().contains(&f.binding));
    assert_eq!(
        f.browser
            .post(REVIEW, json!({"intent":reference}))
            .await
            .status(),
        409
    );
    assert_eq!(
        f.browser
            .post(
                DECIDE,
                json!({"confirmation":view["confirmation"],"approve":true,"group_refs":GROUPS})
            )
            .await
            .status(),
        400
    );
    assert_eq!(
        f.browser
            .post(DECIDE, json!({"confirmation":fresh(),"approve":true}))
            .await
            .status(),
        409
    );
    assert_eq!(f.script.lock().unwrap().len(), 1);
    let response = body(f.decision(&view, false).send().await.unwrap()).await;
    assert!(
        response["redirect_uri"]
            .as_str()
            .unwrap()
            .starts_with(CALLBACK)
    );
    assert!(
        response["redirect_uri"]
            .as_str()
            .unwrap()
            .contains("error=access_denied")
    );
    assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 409);
    let receipt = body(f.status(&request).send().await.unwrap()).await;
    assert_eq!(receipt["state"], "declined");
    assert_eq!(f.script.lock().unwrap().len(), 1);
    f.no_rights().await;
}

#[tokio::test]
async fn join_two_groups_and_concurrent_decisions_submit_each_once_without_writer_rights() {
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(
        &server,
        &[JoinResult::Refused, JoinResult::PendingApproval],
        |_| {},
    )
    .await;
    let (request, token) = f.start(GROUPS).await;
    let view = f.review(&token).await;
    assert_eq!(view["groups"][0]["action"], "join");
    assert_eq!(view["groups"][1]["action"], "request_approval");
    let (one, two) = tokio::join!(
        f.decision(&view, true).send(),
        f.decision(&view, true).send()
    );
    let mut results = [one.unwrap(), two.unwrap()];
    results.sort_by_key(|r| r.status());
    assert_eq!(results[1].status(), 409);
    let response = body(results.into_iter().next().unwrap()).await;
    assert!(
        response["redirect_uri"]
            .as_str()
            .unwrap()
            .starts_with(CALLBACK)
    );
    let status = body(f.status(&request).send().await.unwrap()).await;
    assert_eq!(status["state"], "finished");
    assert_eq!(
        status["groups"],
        json!([
            {"group_ref":"supergroup:42","outcome":"refused","membership":"not_member"},
            {"group_ref":"supergroup:43","outcome":"pending_approval","membership":"not_member"}
        ])
    );
    assert!(f.script.lock().unwrap().is_empty());
    assert_eq!(
        server
            .backend(CREATE)
            .json(&super::joins::request(&f.binding, &GROUPS[1..]))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    f.no_rights().await;
}

#[tokio::test]
async fn join_pending_negative_then_confirmed_is_read_only_and_durable() {
    use std::sync::atomic::AtomicBool;
    for (reply, initial, status) in [
        (JoinResult::PendingApproval, "pending_approval", 200),
        (JoinResult::Unknown, "delivery_unknown", 503),
        (JoinResult::Accepted, "delivery_unknown", 200),
    ] {
        let server = server(Some(json!(GROUPS))).await;
        let joined = Arc::new(AtomicBool::new(false));
        let f = Fixture::new(&server, &[reply, JoinResult::Refused], |m| {
            m.joined_after = Some(Arc::clone(&joined))
        })
        .await;
        let (req, token) = f.start(&GROUPS[1..]).await;
        let view = f.review(&token).await;
        let approved = f.decision(&view, true).send().await.unwrap();
        assert_eq!(approved.status(), status);
        for _ in 0..2 {
            let receipt = body(f.status(&req).send().await.unwrap()).await;
            assert_eq!(receipt["groups"][0]["outcome"], initial);
            assert_eq!(receipt["groups"][0]["membership"], "not_member");
        }
        assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 409);
        assert_eq!(
            server
                .backend(CREATE)
                .json(&request(&f.binding, &GROUPS[1..]))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
        joined.store(true, Ordering::SeqCst);
        let receipt = body(f.status(&req).send().await.unwrap()).await;
        assert_eq!(receipt["groups"][0]["outcome"], "joined");
        assert_eq!(receipt["groups"][0]["membership"], "member");
        assert_eq!(f.script.lock().unwrap().len(), 1);
        f.no_rights().await;
    }
}

#[tokio::test]
async fn join_preflight_skips_current_members_and_unavailable_targets() {
    for unavailable in [true, false] {
        let server = server(Some(json!(GROUPS))).await;
        let f = Fixture::new(&server, &[JoinResult::Refused], |data| {
            let grammers_client::tl::enums::Chat::Channel(first) = &mut data.dialogs[0] else {
                panic!("channel")
            };
            first.left = false;
            if unavailable {
                data.dialogs.pop();
            }
        })
        .await;
        let (op, token) = f.start(GROUPS).await;
        let view = f.review(&token).await;
        assert_eq!(view["groups"][0]["action"], "already_member");
        if unavailable {
            assert_eq!(view["groups"][1]["action"], "unavailable");
            assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 400);
            assert_eq!(f.decision(&view, false).send().await.unwrap().status(), 200);
            assert_eq!(f.script.lock().unwrap().len(), 1);
        } else {
            assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 200);
            let status = body(f.status(&op).send().await.unwrap()).await;
            assert_eq!(status["groups"][0]["outcome"], "already_member");
            assert_eq!(status["groups"][1]["outcome"], "refused");
            assert!(f.script.lock().unwrap().is_empty());
        }
        f.no_rights().await;
    }
}

#[tokio::test]
async fn join_stale_credential_changed_owner_and_logout_never_submit() {
    for change in ["owner", "binding", "logout", "expired", "concurrent_unlink"] {
        let server = server(Some(json!(GROUPS))).await;
        let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
        let (req, token) = f.start(&GROUPS[..1]).await;
        let view = f.review(&token).await;
        let hosted = success(server.state.hosted());
        let decision = || f.decision(&view, true).send();
        let response = match change {
            "owner" => {
                f.owner.store(202, Ordering::SeqCst);
                decision().await.unwrap()
            }
            "binding" => {
                assert!(!success(
                    tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(
                        false
                    ))
                    .await
                ));
                assert_eq!(f.status(&req).send().await.unwrap().status(), 403);
                decision().await.unwrap()
            }
            "logout" => {
                assert_eq!(f.browser.delete("/v1/session").await.status(), 204);
                decision().await.unwrap()
            }
            "expired" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(302)).await;
                tokio::time::resume();
                decision().await.unwrap()
            }
            _ => {
                f.gate.arm();
                let pending = tokio::spawn(decision());
                tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
                    .await
                    .expect("prepare");
                let guard = hosted.transition.try_lock().expect("no lock during lookup");
                hosted
                    .store
                    .retire(DIRECT_ISSUER, "101", unix_now().unwrap())
                    .await
                    .unwrap();
                drop(guard);
                f.gate.release.notify_one();
                pending.await.unwrap().unwrap()
            }
        };
        assert!(
            response.status().is_client_error(),
            "{change} {}",
            response.status()
        );
        assert_eq!(f.script.lock().unwrap().len(), 1, "{change}");
        f.no_rights().await;
    }
}

#[tokio::test]
async fn join_flood_or_revocation_stops_the_next_target() {
    for (first, expected) in [
        (JoinResult::Flood(90), 429),
        (JoinResult::Revoked, 403),
        (JoinResult::Unknown, 503),
    ] {
        let server = server(Some(json!(GROUPS))).await;
        let f = Fixture::new(&server, &[first, JoinResult::Accepted], |_| {}).await;
        let (op, token) = f.start(GROUPS).await;
        let view = f.review(&token).await;
        let response = f.decision(&view, true).send().await.unwrap();
        assert_eq!(response.status(), expected);
        let result = f.status(&op).send().await.unwrap();
        if expected == 429 {
            assert!(response.headers().contains_key("retry-after"));
            assert_eq!(result.status(), 429);
            assert_eq!(
                server
                    .backend(CREATE)
                    .json(&request(&f.binding, &GROUPS[1..]))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                429
            );
        } else {
            let receipt = body(result).await;
            assert_eq!(receipt["groups"][1]["outcome"], "not_attempted");
        }
        assert_eq!(f.script.lock().unwrap().len(), 1);
        f.no_rights().await;
    }
}

#[tokio::test]
async fn join_status_and_decision_reject_wrong_credentials_and_unconfirmed_prior_access() {
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
    let (req, token) = f.start(GROUPS).await;
    let status = body(f.status(&req).send().await.unwrap()).await;
    assert_eq!(status["state"], "awaiting");
    assert_eq!(status["groups"][0]["membership"], "not_checked");
    for change in [
        json!({"telegram_user_id":"101","session_binding":fresh(),"operation_id":req["operation_id"]}),
        json!({"telegram_user_id":"202","session_binding":f.binding,"operation_id":req["operation_id"]}),
    ] {
        assert_eq!(
            server
                .backend(STATUS)
                .json(&change)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let view = f.review(&token).await;
    assert_eq!(
        f.decision(&view, true)
            .header("x-csrf-token", fresh())
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        server
            .backend("group-join-decision")
            .json(&json!({"confirmation":view["confirmation"],"approve":true}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(f.script.lock().unwrap().len(), 1);
    f.no_rights().await;
}

#[tokio::test]
async fn join_throttled_review_retries_only_the_read_not_a_consumed_confirmation() {
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
    let (_, token) = f.start(&GROUPS[..1]).await;
    let hosted = success(server.state.hosted());
    let generation = hosted
        .store
        .active(DIRECT_ISSUER, "101")
        .await
        .unwrap()
        .unwrap();
    let lease = success(hosted.recording_lease(&generation));
    lease.limiter().acquire(60).await.unwrap();
    let response = f.browser.post(REVIEW, json!({"intent":token})).await;
    assert_eq!(response.status(), 429);
    assert!(response.headers().contains_key("retry-after"));
    // The same opaque review is still valid after a rate refusal.
    assert_eq!(
        f.browser
            .post(REVIEW, json!({"intent":token}))
            .await
            .status(),
        429
    );
    assert_eq!(f.script.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn join_approval_rechecks_nonmembership_and_never_joins_an_already_joined_target() {
    use std::sync::atomic::AtomicBool;
    let joined = Arc::new(AtomicBool::new(false));
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::Accepted], |m| {
        m.joined_after = Some(Arc::clone(&joined))
    })
    .await;
    let (op, token) = f.start(&GROUPS[..1]).await;
    let view = f.review(&token).await;
    joined.store(true, Ordering::SeqCst);
    assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 200);
    let receipt = body(f.status(&op).send().await.unwrap()).await;
    assert_eq!(receipt["groups"][0]["outcome"], "already_member");
    assert_eq!(receipt["groups"][0]["membership"], "member");
    assert_eq!(f.script.lock().unwrap().len(), 1);
    f.no_rights().await;
}

#[tokio::test]
async fn join_cannot_change_its_reviewed_action_or_title_at_confirmation() {
    for change in ["mode", "title"] {
        let server = server(Some(json!(GROUPS))).await;
        let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
        let (op, token) = f.start(&GROUPS[..1]).await;
        let view = f.review(&token).await;
        {
            let mut mem = success(success(server.state.direct()).memory());
            let key: [u8; 32] =
                Sha256::digest(view["confirmation"].as_str().unwrap().as_bytes()).into();
            mem.joins
                .get_mut(&key)
                .unwrap()
                .change_review(change == "mode");
        }
        assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 200);
        let receipt = body(f.status(&op).send().await.unwrap()).await;
        assert_eq!(receipt["groups"][0]["outcome"], "unavailable");
        assert_eq!(f.script.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn join_confirmed_cancellation_at_the_gate_does_not_fabricate_an_uncertain_write() {
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
    let (op, token) = f.start(GROUPS).await;
    let view = f.review(&token).await;
    success(success(server.state.direct()).memory()).stop_join_after_mark = true;
    assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 403);
    let receipt = body(f.status(&op).send().await.unwrap()).await;
    assert_eq!(receipt["state"], "finished");
    for row in receipt["groups"].as_array().unwrap() {
        assert_eq!(row["outcome"], "not_attempted");
    }
    assert_eq!(f.script.lock().unwrap().len(), 1);
    assert_eq!(f.decision(&view, true).send().await.unwrap().status(), 409);
    f.start(GROUPS).await;
}

#[test]
fn join_policy_rejects_unpinned_private_duplicate_and_disallowed_targets() {
    let hosted: HostedConfig = serde_json::from_value(json!({
        "data_root":"unused","telegram":{"api_id":1,"api_hash":"fictional"},
        "registered_clients":["app"],"sending_enabled":true,
        "eligible_groups":["supergroup:42","supergroup:43"],
        "group_text_clients":{"app":["supergroup:42","supergroup:43","supergroup:44"]}
    }))
    .unwrap();
    let auth = |groups: Value| {
        serde_json::from_value::<TelegramAuthConfig>(json!({"public_origin":ORIGIN,"clients":{
            "app":{"name":"Example","redirect_uri":CALLBACK,"secret_env":"ONE","join_groups":groups,
                "group_usernames":{"supergroup:42":"example_one","supergroup:44":"suspended"}}
        }}))
    };
    for bad in [
        json!(["chat:42"]),
        json!(["supergroup:42", "supergroup:42"]),
        json!(["supergroup:43"]),
        json!(["supergroup:44"]),
        json!(["https://t.me/+private"]),
    ] {
        assert!(
            auth(bad)
                .unwrap()
                .validate(&hosted, |_| Some(SECRET.into()))
                .is_err()
        );
    }
    assert!(auth(Value::Null).is_err());
    assert!(
        auth(json!([]))
            .unwrap()
            .validate(&hosted, |_| Some(SECRET.into()))
            .is_ok()
    );
}

#[tokio::test]
async fn join_existing_writer_and_a_second_owner_session_cannot_approve_for_the_reviewing_tab() {
    use crate::contracts::ReplaceGroupSendGrant;
    let server = server(Some(json!(GROUPS))).await;
    let f = Fixture::new(&server, &[JoinResult::Accepted], |_| {}).await;
    let hosted = success(server.state.hosted());
    let generation = hosted
        .store
        .active(DIRECT_ISSUER, "101")
        .await
        .unwrap()
        .unwrap();
    let grant = hosted
        .store
        .replace_group_send_grant(
            &generation,
            "app",
            ReplaceGroupSendGrant {
                generation: generation.id().to_owned(),
                expected_revision: 0,
                group_refs: vec![GROUPS[0].to_owned()],
            },
        )
        .await
        .unwrap();
    let (op, token) = f.start(&GROUPS[..1]).await;
    let view = f.review(&token).await;
    let mut other = server.start(None, "identity", true).await;
    other.phone().await;
    let retained = body(
        other
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    assert_eq!(retained["generation"], generation.id());
    let _ = other.decision(json!({"approve":false})).await;
    let attempt = other
        .post(
            DECIDE,
            json!({"confirmation":view["confirmation"],"approve":true}),
        )
        .await;
    assert_eq!(attempt.status(), 403);
    let before = body(f.status(&op).send().await.unwrap()).await;
    assert_eq!(before["state"], "awaiting");
    let denied = body(f.decision(&view, false).send().await.unwrap()).await;
    let url = url::Url::parse(denied["redirect_uri"].as_str().unwrap()).unwrap();
    let query = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(query["state"], op["state"].as_str().unwrap());
    assert_eq!(query["operation_id"], op["operation_id"].as_str().unwrap());
    assert_eq!(query["error"], "access_denied");
    assert_eq!(query.len(), 3);
    assert_eq!(f.script.lock().unwrap().len(), 1);
    let after = hosted
        .store
        .load_group_send_grant(&generation, "app")
        .await
        .unwrap()
        .0;
    assert_eq!(after.group_refs, grant.group_refs);
    assert_eq!(after.revision, grant.revision);
}
