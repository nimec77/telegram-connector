//! Actual HTTP handoff over numeric loopback. Only Telegram and directory I/O are replaced.

mod eligibility;
mod joins;

use super::login::{Action, Session, Start};
use super::*;
use crate::identity::{DIRECT_ISSUER, unix_now};
use crate::service::browser_auth::random_value;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use telegram_core::config::TelegramConfig;
use telegram_core::telegram::client::LoginStep;

const ORIGIN: &str = "https://api.example";
const CALLBACK: &str = "https://app.example/callback";
const LOGIN: &str = "/v1/telegram/login";
const SECRET: &str = "confidential-example-value-redacted-01";
const OTHER: &str = "confidential-example-value-redacted-02";

struct Fake(i64);

#[async_trait::async_trait]
impl Session for Fake {
    async fn advance(&mut self, action: &Action, _: &str) -> Result<LoginStep, ApiError> {
        Ok(match action {
            Action::Start(Start::Phone { phone }) if phone.expose_secret() == "+99999" => {
                return Err(crate::service::http_error::from_telegram(
                    telegram_core::error::Error::RateLimit {
                        retry_after_seconds: 87,
                        detail: "private".into(),
                    },
                ));
            }
            Action::Start(Start::Phone { .. }) => LoginStep::Code,
            Action::Code(_) => LoginStep::Password,
            Action::Password(_) => LoginStep::Authorized,
            Action::Start(Start::Qr {}) => {
                self.0 = 202;
                LoginStep::Qr {
                    token: b"private-qr-sentinel".to_vec(),
                    expires: unix_now()? as i64 + 30,
                }
            }
            Action::Inspect => LoginStep::Authorized,
        })
    }
    async fn finish(&mut self) -> Result<i64, ApiError> {
        Ok(self.0)
    }
}

struct Server {
    http: Client,
    url: String,
    state: Arc<ServiceState>,
    task: tokio::task::JoinHandle<()>,
    _root: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        self.state.hosted.as_ref().unwrap().cancellation.cancel();
    }
}
struct Browser<'a> {
    server: &'a Server,
    cookies: String,
    csrf: String,
    verifier: String,
    state: String,
}

fn success<T>(r: Result<T, ApiError>) -> T {
    r.unwrap_or_else(|e| panic!("unexpected error {:?}", e.0))
}
fn fresh() -> String {
    random_value().expect("entropy")
}
fn cookies(response: &Response) -> String {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|h| h.to_str().unwrap().split(';').next().unwrap())
        .filter(|c| !c.ends_with('='))
        .collect::<Vec<_>>()
        .join("; ")
}
async fn body(response: Response) -> Value {
    assert!(
        response.status().is_success(),
        "unexpected status {}",
        response.status()
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    response.json().await.unwrap()
}
#[derive(Default)]
struct DiscoveryOptions {
    enabled: bool,
    diagnostics: bool,
    joined_groups: bool,
}

impl Server {
    async fn new(enabled: bool) -> Self {
        Self::using(enabled, |_: TelegramConfig, _| {
            Box::pin(async { Ok(Box::new(Fake(101)) as Box<dyn Session>) })
        })
        .await
    }

    async fn using(enabled: bool, open: login::Open) -> Self {
        Self::with_directory(enabled, open, &["supergroup:42"]).await
    }

    async fn with_directory(enabled: bool, open: login::Open, groups: &[&str]) -> Self {
        Self::with_clients(enabled, open, groups, &[]).await
    }

    async fn with_clients(
        enabled: bool,
        open: login::Open,
        groups: &[&str],
        other: &[&str],
    ) -> Self {
        Self::options(enabled, open, groups, other, None, None).await
    }

    async fn options(
        enabled: bool,
        open: login::Open,
        groups: &[&str],
        other: &[&str],
        usernames: Option<Value>,
        joins: Option<Value>,
    ) -> Self {
        Self::configured(
            enabled,
            open,
            groups,
            other,
            usernames,
            joins,
            DiscoveryOptions::default(),
        )
        .await
    }

    async fn configured(
        enabled: bool,
        open: login::Open,
        groups: &[&str],
        other: &[&str],
        usernames: Option<Value>,
        joins: Option<Value>,
        discovery: DiscoveryOptions,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut config: HostedConfig = serde_json::from_value(json!({
            "data_root":root.path(),"telegram":{"api_id":1,"api_hash":"fictional"},
            "registered_clients":["app","other"], "sending_enabled":enabled,
            "eligible_groups":groups,
            "group_text_clients":{"app":["supergroup:42","supergroup:43"],"other":other}
        }))
        .unwrap();
        if enabled {
            config.set_group_send_key("x".repeat(32).into());
        }
        if usernames.is_some() || discovery.enabled || discovery.joined_groups {
            // Explicitly seeded tokens must outlast wall-clock jitter in the RPC accounting tests.
            config.rate_limiting.refill_rate = 0.001;
        }
        let mut registration = json!({"public_origin":ORIGIN,"clients":{
            "app":{"name":"Example","redirect_uri":CALLBACK,"secret_env":"ONE"},
            "other":{"name":"Other","redirect_uri":CALLBACK,"secret_env":"TWO"}
        }});
        if let Some(usernames) = usernames {
            registration["clients"]["app"]["group_usernames"] = usernames;
        }
        if let Some(groups) = joins {
            registration["clients"]["app"]["join_groups"] = groups;
        }
        if discovery.enabled {
            registration["clients"]["app"]["membership_dialog_discovery"] = json!(true);
        }
        if discovery.diagnostics {
            registration["clients"]["app"]["membership_discovery_diagnostics"] = json!(true);
        }
        if discovery.joined_groups {
            registration["clients"]["app"]["membership_joined_groups"] = json!(true);
        }
        let auth: TelegramAuthConfig = serde_json::from_value(registration).unwrap();
        let mut auth = success(auth.validate(&config, |name| {
            Some(SecretString::from(if name == "ONE" {
                SECRET
            } else {
                OTHER
            }))
        }));
        auth.open = open;
        auth.groups = Some(
            groups
                .iter()
                .map(|s| ((*s).into(), "Example".into()))
                .collect(),
        );
        let hosted = success(Hosted::open_direct(config).await);
        success(tokens::recover(&hosted).await);
        let state = state(hosted, auth);
        let app = router(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            http,
            url,
            state,
            task,
            _root: root,
        }
    }
    fn backend(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/v1/telegram/{path}", self.url))
            .basic_auth("app", Some(SECRET))
    }
    async fn browser(&self, expected: Option<&str>, scope: &str) -> Browser<'_> {
        self.start(expected, scope, false).await
    }
    async fn start(&self, expected: Option<&str>, scope: &str, persistent: bool) -> Browser<'_> {
        let verifier = fresh();
        let state = fresh();
        let mut request = json!({"purpose":"sign_in","scope":scope,"redirect_uri":CALLBACK,"state":state,
            "code_challenge_method":"S256","code_challenge":URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))});
        if let Some(id) = expected {
            request["purpose"] = json!("connect");
            request["expected_telegram_user_id"] = json!(id);
        }
        let mut transaction = self.backend("transactions");
        if persistent {
            transaction = transaction.header("Prefer", "persistent-session");
        }
        let auth = body(transaction.json(&request).send().await.unwrap()).await;
        assert_eq!(
            self.backend("transactions")
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let response = self
            .http
            .get(
                auth["authorization_url"]
                    .as_str()
                    .unwrap()
                    .replace(ORIGIN, &self.url),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303);
        let mut browser = Browser {
            server: self,
            cookies: cookies(&response),
            csrf: String::new(),
            verifier,
            state,
        };
        let view = body(browser.get(LOGIN).await).await;
        assert_eq!(view["step"], "ready");
        browser.csrf = view["csrf_token"].as_str().unwrap().to_owned();
        browser
    }
    fn context(&self, token: &str) -> RequestBuilder {
        self.http
            .get(format!("{}/v1/group-sends/context", self.url))
            .bearer_auth(token)
    }
}
impl Browser<'_> {
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.server
            .http
            .request(method, format!("{}{path}", self.server.url))
            .header("cookie", &self.cookies)
            .header("origin", ORIGIN)
            .header("x-csrf-token", &self.csrf)
    }
    async fn get(&self, path: &str) -> Response {
        self.request(Method::GET, path).send().await.unwrap()
    }
    async fn post(&self, path: &str, body: Value) -> Response {
        self.request(Method::POST, path)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
    async fn delete(&self, path: &str) -> Response {
        self.request(Method::DELETE, path).send().await.unwrap()
    }
    async fn verified(&mut self, response: Response, id: &str) {
        let old = std::mem::replace(&mut self.cookies, cookies(&response));
        assert!(self.cookies.starts_with("__Host-direct_owner="));
        let view = body(response).await;
        assert_eq!(view["telegram_user_id"], id);
        assert_eq!(view["retained"], false);
        assert_ne!(view["csrf_token"], self.csrf);
        self.csrf = view["csrf_token"].as_str().unwrap().into();
        assert_eq!(
            self.server
                .http
                .get(format!("{}{LOGIN}", self.server.url))
                .header("cookie", old)
                .header("origin", ORIGIN)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    async fn phone(&mut self) {
        assert_eq!(
            self.post(
                "/v1/telegram/login/password",
                json!({"password":"sentinel-password"})
            )
            .await
            .status(),
            409
        );
        assert_eq!(
            body(
                self.post(LOGIN, json!({"method":"phone","phone":"+00000"}))
                    .await
            )
            .await["step"],
            "code"
        );
        assert_eq!(
            self.post(LOGIN, json!({"method":"phone","phone":"+00000"}))
                .await
                .status(),
            409
        );
        assert_eq!(body(self.get(LOGIN).await).await["step"], "code");
        assert_eq!(
            body(
                self.post("/v1/telegram/login/code", json!({"code":"sentinel-code"}))
                    .await
            )
            .await["step"],
            "password"
        );
        let response = self
            .post(
                "/v1/telegram/login/password",
                json!({"password":"sentinel-password"}),
            )
            .await;
        self.verified(response, "101").await;
    }
    async fn decision(&self, data: Value) -> String {
        let answer = body(self.post("/v1/telegram/decision", data).await).await;
        let url = Url::parse(answer["redirect_uri"].as_str().unwrap()).unwrap();
        assert!(url.as_str().starts_with(CALLBACK));
        let params = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
        assert_eq!(params.len(), 2);
        assert_eq!(params["state"], self.state);
        params
            .get("code")
            .or_else(|| params.get("error"))
            .unwrap()
            .to_owned()
    }
    fn exchange(&self, code: &str, verifier: &str, uri: &str, other: bool) -> RequestBuilder {
        let (client, secret) = if other {
            ("other", OTHER)
        } else {
            ("app", SECRET)
        };
        self.server
            .http
            .post(format!("{}/v1/telegram/token", self.server.url))
            .basic_auth(client, Some(secret))
            .form(&[
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", uri),
                ("grant_type", "authorization_code"),
            ])
    }
}

#[tokio::test]
async fn persistent_login_requires_one_preference_and_identity_sign_in() {
    let server = Server::new(true).await;
    let mut request = json!({
        "purpose":"sign_in", "scope":"identity", "redirect_uri":CALLBACK,
        "state":fresh(), "code_challenge":fresh(), "code_challenge_method":"S256"
    });
    let create = |value: &str| server.backend("transactions").header("Prefer", value);
    for invalid in [
        create("respond-async"),
        create("persistent-session, respond-async"),
        create("persistent-session").header("Prefer", "persistent-session"),
    ] {
        assert_eq!(invalid.json(&request).send().await.unwrap().status(), 400);
    }
    let persistent = |body: &Value| create("persistent-session").json(body).send();
    request["scope"] = json!(transactions::WRITER);
    assert_eq!(persistent(&request).await.unwrap().status(), 400);
    request["scope"] = json!("identity");
    request["purpose"] = json!("connect");
    request["expected_telegram_user_id"] = json!("101");
    assert_eq!(persistent(&request).await.unwrap().status(), 400);
    // Rejecting the preference must not consume the client's state.
    assert_eq!(
        server
            .backend("transactions")
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        201
    );
}

#[tokio::test]
async fn persistent_login_status_requires_an_exact_private_form() {
    let server = Server::new(false).await;
    let binding = fresh();
    let form = [
        ("grant_type", "session_status"),
        ("telegram_user_id", "101"),
        ("session_binding", binding.as_str()),
    ];
    let check = |fields: &[(&str, &str)]| server.backend("token").form(fields);
    for (name, value) in [("Origin", ORIGIN), ("Cookie", "session=browser")] {
        assert_eq!(
            check(&form)
                .header(name, value)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    let [grant, user, proof] = form;
    for invalid in [
        &[grant, user][..],
        &[grant, user, ("session_binding", "invalid")],
        &[grant, ("telegram_user_id", "01"), proof],
        &[grant, user, proof, proof],
        &[grant, user, proof, ("refresh_token", &binding)],
        &[grant, user, proof, ("extra", "field")],
    ] {
        assert_eq!(check(invalid).send().await.unwrap().status(), 400);
    }
    assert_eq!(
        body(check(&form).send().await.unwrap()).await,
        json!({"active":false})
    );
}

#[tokio::test]
async fn persistent_login_requires_consent_and_follows_one_generation() {
    let server = Server::new(false).await;
    let mut browser = server.start(None, "identity", true).await;
    browser.phone().await;
    assert_eq!(
        browser
            .post("/v1/telegram/decision", json!({"approve":true}))
            .await
            .status(),
        400
    );
    assert_eq!(
        body(browser.get(LOGIN).await).await["persistent_session"],
        true
    );
    let view = body(
        browser
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    assert_eq!(view["retained"], true);
    let code = browser.decision(json!({"approve":true})).await;
    let answer = body(
        browser
            .exchange(&code, &browser.verifier, CALLBACK, false)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let binding = answer["session_binding"].as_str().expect("binding");
    assert_eq!(URL_SAFE_NO_PAD.decode(binding).unwrap().len(), 32);
    assert_eq!(
        answer,
        json!({"telegram_user_id":"101","scope":"identity","group_refs":[],
        "sending_enabled":false,"session_binding":binding})
    );
    let status = |client: &str, secret: &str, user: &str| {
        server
            .http
            .post(format!("{}/v1/telegram/token", server.url))
            .basic_auth(client, Some(secret))
            .form(&[
                ("grant_type", "session_status"),
                ("telegram_user_id", user),
                ("session_binding", binding),
            ])
            .send()
    };
    for (id, key, user) in [("other", OTHER, "101"), ("app", SECRET, "202")] {
        assert_eq!(
            body(status(id, key, user).await.unwrap()).await,
            json!({"active":false})
        );
    }
    assert_eq!(status("other", SECRET, "101").await.unwrap().status(), 401);
    assert_eq!(browser.delete("/v1/account/link").await.status(), 200);
    assert_eq!(
        body(status("app", SECRET, "101").await.unwrap()).await,
        json!({"active":false})
    );
    let mut next = server.start(None, "identity", true).await;
    next.phone().await;
    body(
        next.post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    assert_eq!(
        body(status("app", SECRET, "101").await.unwrap()).await,
        json!({"active":false})
    );
}

#[tokio::test]
async fn persistent_login_allows_denial_without_retention() {
    let server = Server::new(false).await;
    let mut browser = server.start(None, "identity", true).await;
    browser.phone().await;
    assert_eq!(
        browser.decision(json!({"approve":false})).await,
        "access_denied"
    );
    let store = &server.state.hosted.as_ref().unwrap().store;
    assert!(store.active(DIRECT_ISSUER, "101").await.unwrap().is_none());
}

#[tokio::test]
async fn isolated_browsers_only_exchange_their_approved_identity_once() {
    let server = Server::new(false).await;
    let mut a = server.browser(Some("101"), "identity").await;
    let mut b = server.browser(None, "identity").await;
    std::mem::swap(&mut a.csrf, &mut b.csrf);
    assert_eq!(a.post(LOGIN, json!({"method":"qr"})).await.status(), 403);
    std::mem::swap(&mut a.csrf, &mut b.csrf);
    a.phone().await;
    assert_eq!(
        body(b.post(LOGIN, json!({"method":"qr"})).await).await["step"],
        "qr"
    );
    b.verified(b.get(LOGIN).await, "202").await;
    let code = a.decision(json!({"approve":true})).await;
    assert_eq!(b.decision(json!({"approve":false})).await, "access_denied");
    for (verifier, uri, other, status) in [
        (&b.verifier, CALLBACK, false, 401),
        (&a.verifier, "https://wrong.example/", false, 400),
        (&a.verifier, CALLBACK, true, 401),
    ] {
        assert_eq!(
            a.exchange(&code, verifier, uri, other)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let redeem = || a.exchange(&code, &a.verifier, CALLBACK, false).send();
    let (first, second) = tokio::join!(redeem(), redeem());
    let mut results = [first.unwrap(), second.unwrap()];
    results.sort_by_key(|r| r.status());
    assert_eq!(results[1].status(), 401);
    assert_eq!(
        body(results.into_iter().next().unwrap()).await,
        json!({"telegram_user_id":"101","sending_enabled":false,"group_refs":[],"scope":"identity"})
    );
    let store = &server.state.hosted.as_ref().unwrap().store;
    for id in ["101", "202"] {
        assert!(store.active(DIRECT_ISSUER, id).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn foreign_qr_does_not_disclose_or_link_and_cancel_invalidates_attempt() {
    let server = Server::new(false).await;
    let a = server.browser(Some("101"), "identity").await;
    let qr = body(a.post(LOGIN, json!({"method":"qr"})).await).await;
    assert!(qr["qr"].as_array().unwrap().len() > 20);
    assert!(!qr.to_string().contains("sentinel"));
    let result = a.get(LOGIN).await;
    assert_eq!(result.status(), 403);
    let error = result.text().await.unwrap();
    assert!(!error.contains("202") && !error.contains("101") && !error.contains("sentinel"));
    assert_eq!(a.get("/v1/session").await.status(), 401);
    let b = server.browser(None, "identity").await;
    assert_eq!(b.post(LOGIN, json!({"method":"qr"})).await.status(), 200);
    assert_eq!(b.delete(LOGIN).await.status(), 204);
    assert_eq!(b.get(LOGIN).await.status(), 401);
    let hosted = server.state.hosted.as_ref().unwrap();
    assert!(
        hosted
            .store
            .active(DIRECT_ISSUER, "202")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        hosted
            .lease_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn explicit_retention_grant_and_unlink_have_distinct_effects() {
    let server = Server::new(true).await;
    let mut browser = server.browser(Some("101"), transactions::WRITER).await;
    browser.phone().await;
    assert_eq!(
        browser
            .post("/v1/telegram/decision", json!({"approve":true}))
            .await
            .status(),
        400
    );
    let view = body(
        browser
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    let generation = &view["generation"];
    assert!(generation.is_string());
    let csrf = std::mem::replace(&mut browser.csrf, fresh());
    for route in ["/v1/account/groups", "/v1/account/group-send-grants/app"] {
        assert_eq!(browser.get(route).await.status(), 403, "stale picker tab");
    }
    browser.csrf = csrf;
    let path = "/v1/account/group-send-grants/app";
    assert_eq!(body(browser.get(path).await).await["revision"], 0);
    let grant =
        json!({"generation":generation,"expected_revision":0,"group_refs":["supergroup:42"]});
    assert_eq!(
        browser
            .request(Method::PUT, path)
            .json(&grant)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        body(browser.get("/v1/account/groups").await).await["groups"][0]["name"],
        "Example"
    );
    let mut denied = grant.clone();
    denied["group_refs"] = json!(["supergroup:43"]);
    assert_eq!(
        browser
            .post(
                "/v1/telegram/decision",
                json!({"approve":true,"grant":denied})
            )
            .await
            .status(),
        403
    );
    let code = browser
        .decision(json!({"approve":true,"grant":grant}))
        .await;
    let result = body(
        browser
            .exchange(&code, &browser.verifier, CALLBACK, false)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let access = result["access_token"].as_str().unwrap();
    assert_eq!(
        body(server.context(access).send().await.unwrap()).await["telegram_user_id"],
        "101"
    );
    assert_eq!(
        browser
            .post("/v1/telegram/decision", json!({"approve":false}))
            .await
            .status(),
        403
    );
    assert_eq!(browser.delete("/v1/account/link").await.status(), 200);
    assert_eq!(browser.get("/v1/session").await.status(), 401);
    assert_eq!(server.context(access).send().await.unwrap().status(), 401);
    let store = &server.state.hosted.as_ref().unwrap().store;
    assert!(store.active(DIRECT_ISSUER, "101").await.unwrap().is_none());
}

#[tokio::test]
async fn expired_code_and_logged_out_browser_cannot_restore_a_connection() {
    let server = Server::new(false).await;
    let mut browser = server.browser(None, "identity").await;
    browser.phone().await;
    let code = browser.decision(json!({"approve":true})).await;
    for v in success(success(server.state.direct()).memory())
        .codes
        .values_mut()
    {
        v.expires = tokio::time::Instant::now();
    }
    assert_eq!(
        browser
            .exchange(&code, &browser.verifier, CALLBACK, false)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let mut other = server.browser(None, "identity").await;
    other.phone().await;
    assert_eq!(
        other
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await
            .status(),
        200
    );
    assert_eq!(other.delete("/v1/session").await.status(), 204);
    assert_eq!(other.get("/v1/session").await.status(), 401);
    assert!(
        server
            .state
            .hosted
            .as_ref()
            .unwrap()
            .store
            .active(DIRECT_ISSUER, "101")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn change_account_keeps_only_the_unexpired_request() {
    let server = Server::new(false).await;
    let mut b = server.browser(None, "identity").await;
    b.phone().await;
    let restart = b.delete(LOGIN).await;
    assert_eq!(restart.status(), 204);
    assert_eq!(b.get(LOGIN).await.status(), 401);
    b.cookies = cookies(&restart);
    let next = body(b.get(LOGIN).await).await;
    assert_eq!(next["step"], "ready");
    assert_eq!(next["client_id"], "app");
    assert_ne!(next["csrf_token"], b.csrf);
    b.csrf = next["csrf_token"].as_str().unwrap().into();
    b.phone().await;
    assert_eq!(b.decision(json!({"approve":false})).await, "access_denied");
}

#[tokio::test]
async fn consent_and_nested_grants_require_named_json_fields() {
    let server = Server::new(true).await;
    let mut b = server.browser(None, transactions::WRITER).await;
    b.phone().await;
    assert_eq!(
        b.post("/v1/telegram/retain", json!([false])).await.status(),
        400
    );
    let view = body(
        b.post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    let grant = json!([view["generation"], 0, ["supergroup:42"]]);
    assert_eq!(
        b.post(
            "/v1/telegram/decision",
            json!({"approve":true,"grant":grant})
        )
        .await
        .status(),
        400
    );
    assert_eq!(
        b.post("/v1/telegram/decision", json!([false]))
            .await
            .status(),
        400
    );
    assert_eq!(b.decision(json!({"approve":false})).await, "access_denied");
}

#[tokio::test]
async fn flood_wait_blocks_new_challenges_and_anonymous_pages_are_bounded() {
    let server = Server::new(false).await;
    let b = server.browser(None, "identity").await;
    let flood = b
        .post(LOGIN, json!({"method":"phone","phone":"+99999"}))
        .await;
    assert_eq!(flood.status(), 429);
    assert_eq!(flood.headers()["retry-after"], "87");
    let second = b.post(LOGIN, json!({"method":"qr"})).await;
    assert_eq!(second.status(), 429);
    assert!(
        second.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 80
    );
    for n in 0..13 {
        let res = server
            .http
            .get(format!("{}/account", server.url))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), if n == 12 { 429 } else { 200 });
    }
}

#[tokio::test]
async fn failure_before_first_rpc_never_creates_a_remote_logout_job() {
    let server = Server::using(false, |_, _| {
        Box::pin(async { Err(ApiError::new(ErrorCode::Unavailable)) })
    })
    .await;
    let b = server.browser(None, "identity").await;
    assert_eq!(b.post(LOGIN, json!({"method":"qr"})).await.status(), 503);
    let store = &server.state.hosted.as_ref().unwrap().store;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let db = store.db.lock().await;
            let mut rows = db.query("SELECT state FROM generations", ()).await.unwrap();
            let Some(row) = rows.next().await.unwrap() else {
                break;
            };
            assert_eq!(row.get::<String>(0).unwrap(), "starting");
            drop(db);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn basic_endpoints_advertise_the_right_challenge() {
    let server = Server::new(false).await;
    for op in [
        "transactions",
        "token",
        "revoke",
        "writer-eligibility",
        "group-memberships",
    ] {
        let response = server
            .http
            .post(format!("{}/v1/telegram/{op}", server.url))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        assert!(
            response.headers()["www-authenticate"]
                .to_str()
                .unwrap()
                .starts_with("Basic ")
        );
    }
}

#[tokio::test]
async fn signed_oidc_and_delegated_tokens_never_select_a_native_session() {
    let server = Server::new(true).await;
    let issuer = crate::identity_http::Fixture::start().await;
    for token in [
        issuer.read_token("101", true),
        issuer.group_token("app", "telegram.group_send", json!({})),
        json!({"user":{"id":101}}).to_string(),
    ] {
        assert_eq!(server.context(&token).send().await.unwrap().status(), 401);
    }
}

#[test]
fn trace_level_login_and_handoff_never_print_sensitive_data() {
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--nocapture",
            "--test-threads=1",
            "isolated_browsers_only_exchange_their_approved_identity_once",
            "foreign_qr_does_not_disclose_or_link_and_cancel_invalidates_attempt",
            "explicit_retention_grant_and_unlink_have_distinct_effects",
            "expired_code_and_logged_out_browser_cannot_restore_a_connection",
            "persistent_login_requires_consent_and_follows_one_generation",
            "eligibility_reports_only_proven_matches_without_granting_anything",
            "memberships_reassigned_name_cannot_fall_back_to_a_cached_match",
            "memberships_discovery_rechecks_only_cold_pins_and_creates_no_access",
            "memberships_revalidate_optional_diagnostics",
            "reaches_the_eighth_page_and_archive_without_extra_target_reads",
            "an_unusable_second_page_preserves_only_the_confirmed_match",
            "retained_account_revalidation_discards_in_flight_membership",
            "join_two_groups_and_concurrent_decisions_submit_each_once_without_writer_rights",
        ])
        .env("RUST_LOG", "trace")
        .output()
        .unwrap();
    assert!(result.status.success());
    // The libtest summary can contain a fixture user ID as its filtered test count.
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    let (diagnostics, summary) = stdout
        .trim_end()
        .rsplit_once('\n')
        .expect("child test summary");
    assert!(summary.starts_with("test result: ok. 13 passed;"));
    let checks: Vec<_> = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| record.get("joined_list").is_some())
        .collect();
    assert_eq!(
        checks,
        [
            json!({"event":"telegram_group_check","stage":"joined_list","outcome":"inconclusive",
               "joined_list":{"complete":false,"paginated":true,"stop":"invalid_page"}}),
            json!({"event":"telegram_group_check","stage":"joined_list","outcome":"complete",
               "joined_list":{"complete":true,"paginated":true,"stop":"exhausted"}}),
        ]
    );
    assert!(
        stderr.contains(r#""event":"telegram_join_http""#),
        "missing join diagnostics"
    );
    assert!(
        stderr.contains(r#""stage":"resolution""#) && stderr.contains("target_mismatch"),
        "missing coarse locator outcome"
    );
    let details: Vec<_> = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| record.get("discovery").is_some())
        .collect();
    assert_eq!(
        details,
        [
            json!({"event":"telegram_group_check","stage":"resolution","outcome":"unresolved_peer",
            "discovery":{"main":"terminal","archive":"terminal","rows":[
                {"ordinal":1,"stage":"recheck","outcome":"verified"},
                {"ordinal":2,"stage":"not_seen","outcome":"unresolved_peer"}
            ]}}),
            json!({"event":"telegram_group_check","stage":"membership","outcome":"complete",
            "discovery":{"main":"not_started","archive":"not_started","rows":[
                {"ordinal":1,"stage":"alias","outcome":"verified"},
                {"ordinal":2,"stage":"direct","outcome":"verified"}
            ]}}),
        ]
    );
    for text in [stderr.as_ref(), diagnostics] {
        for secret in [
            SECRET,
            OTHER,
            "+00000",
            "sentinel-code",
            "sentinel-password",
            "private-qr-sentinel",
            "tg://login",
            "session.db",
            "__Host-direct_",
            "telegram_user_id",
            "access_token",
            "refresh_token",
            "session_binding",
            "supergroup:42",
            "private title",
            "missing_alias",
            "fixture_alias",
            "other title",
            "example_one",
            "example_two",
            "Fixture Group",
            "authorization_url",
            "group_refs",
            "operation_id",
            "urn:telegram-connector",
            "code_verifier",
            "authorization_code",
            "101",
            "202",
        ] {
            assert!(!text.contains(secret), "sensitive diagnostic");
        }
    }
}

#[tokio::test]
async fn unlink_invalidates_other_pending_proofs_and_preexisting_attempts() {
    let server = Server::new(false).await;
    let mut owner = server.browser(Some("101"), "identity").await;
    owner.phone().await;
    assert_eq!(
        owner
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await
            .status(),
        200
    );
    let mut proof = server.browser(Some("101"), "identity").await;
    proof.phone().await;
    let pending = server.browser(Some("101"), "identity").await;
    let unknown = server.browser(None, "identity").await;
    for b in [&pending, &unknown] {
        assert_eq!(
            b.post(LOGIN, json!({"method":"phone","phone":"+00000"}))
                .await
                .status(),
            200
        );
    }
    assert_eq!(owner.delete("/v1/account/link").await.status(), 200);
    assert_eq!(proof.get(LOGIN).await.status(), 401);
    assert_eq!(pending.get(LOGIN).await.status(), 401);
    assert_eq!(
        unknown
            .post("/v1/telegram/login/code", json!({"code":"00000"}))
            .await
            .status(),
        200
    );
    assert_eq!(
        unknown
            .post(
                "/v1/telegram/login/password",
                json!({"password":"sentinel-password"})
            )
            .await
            .status(),
        401
    );
}

#[tokio::test]
async fn pending_capacity_covers_both_login_and_unretained_proof() {
    let server = Server::new(false).await;
    let auth = success(server.state.direct());
    let _others = Arc::clone(&auth.pending)
        .try_acquire_many_owned(127)
        .unwrap();
    let mut owner = server.browser(None, "identity").await;
    owner.phone().await;
    assert_eq!(auth.pending.available_permits(), 0);
    let second = server.browser(None, "identity").await;
    assert_eq!(
        second.post(LOGIN, json!({"method":"qr"})).await.status(),
        429
    );
    assert_eq!(
        owner.decision(json!({"approve":false})).await,
        "access_denied"
    );
    assert_eq!(
        second.post(LOGIN, json!({"method":"qr"})).await.status(),
        200
    );
    assert_eq!(auth.pending.available_permits(), 0);
    assert_eq!(second.delete(LOGIN).await.status(), 204);
    assert_eq!(auth.pending.available_permits(), 1);
}

#[tokio::test]
async fn repeat_proof_reuses_a_valid_link_and_replacement_requires_consent() {
    let server = Server::new(true).await;
    let mut first = server.browser(Some("101"), transactions::WRITER).await;
    first.phone().await;
    let info = body(
        first
            .post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    let initial = &info["generation"];
    let code=first.decision(json!({"approve":true,"grant":{"generation":initial,"expected_revision":0,"group_refs":["supergroup:42"]}})).await;
    let issued = body(
        first
            .exchange(&code, &first.verifier, CALLBACK, false)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let token = issued["access_token"].as_str().unwrap();
    let repeat = async |browser: &Browser<'_>, valid: bool, replace: bool| {
        let request = browser
            .request(Method::POST, "/v1/telegram/retain")
            .build()
            .unwrap();
        owner::retain_checked(
            &server.state,
            request.headers(),
            replace,
            async |_, _, _| Ok(valid),
        )
        .await
    };
    let mut second = server.browser(Some("101"), "identity").await;
    second.phone().await;
    assert_eq!(
        success(repeat(&second, true, false).await).0["generation"],
        *initial
    );
    assert_eq!(
        second.decision(json!({"approve":false})).await,
        "access_denied"
    );
    assert_eq!(server.context(token).send().await.unwrap().status(), 200);
    let mut third = server.browser(Some("101"), "identity").await;
    third.phone().await;
    assert!(matches!(repeat(&third,false,true).await,Err(error) if error.0==ErrorCode::Forbidden));
    assert!(matches!(repeat(&third,false,false).await,Err(error) if error.0==ErrorCode::Conflict));
    assert_eq!(server.context(token).send().await.unwrap().status(), 200);
    assert_ne!(
        success(repeat(&third, false, true).await).0["generation"],
        *initial
    );
    assert_eq!(server.context(token).send().await.unwrap().status(), 401);
    assert_eq!(first.get("/v1/session").await.status(), 401);
    assert_eq!(
        body(third.get("/v1/account/group-send-grants/app").await).await["group_refs"],
        json!([])
    );
}

#[tokio::test]
async fn backend_refresh_and_repeated_disconnect_preserve_browser_and_generation() {
    let server = Server::new(true).await;
    let mut b = server.browser(Some("101"), transactions::WRITER).await;
    b.phone().await;
    let view = body(
        b.post("/v1/telegram/retain", json!({"replace":false}))
            .await,
    )
    .await;
    let grant = json!({"generation":view["generation"],"expected_revision":0,"group_refs":["supergroup:42"]});
    let code = b.decision(json!({"approve":true,"grant":grant})).await;
    let tokens = body(
        b.exchange(&code, &b.verifier, CALLBACK, false)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let refresh = tokens["refresh_token"].as_str().unwrap();
    let rotated = body(
        server
            .backend("token")
            .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    let updated = rotated["access_token"].as_str().unwrap();
    assert_eq!(server.context(updated).send().await.unwrap().status(), 200);
    for _ in 0..2 {
        assert_eq!(
            server
                .backend("revoke")
                .form(&[("token", refresh)])
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
    }
    assert_eq!(server.context(updated).send().await.unwrap().status(), 401);
    assert_eq!(
        body(b.get("/v1/account").await).await["generation"],
        view["generation"]
    );
    assert_eq!(
        body(b.get("/v1/account/group-send-grants/app").await).await["group_refs"],
        json!([])
    );
}

#[tokio::test]
async fn two_group_consent_survives_rotation_and_revoke_for_each_subset() {
    for groups in [
        vec!["supergroup:42"],
        vec!["supergroup:43"],
        vec!["supergroup:42", "supergroup:43"],
    ] {
        let server = Server::with_directory(
            true,
            |_: TelegramConfig, _| Box::pin(async { Ok(Box::new(Fake(101)) as Box<dyn Session>) }),
            &["supergroup:42", "supergroup:43"],
        )
        .await;
        let mut b = server.browser(Some("101"), transactions::WRITER).await;
        b.phone().await;
        let view = body(
            b.post("/v1/telegram/retain", json!({"replace":false}))
                .await,
        )
        .await;
        let start = std::time::Instant::now();
        let directory = body(b.get("/v1/account/groups").await).await;
        eprintln!(
            "Two fictional joined groups, loopback only: {:?}",
            start.elapsed()
        );
        assert_eq!(directory["groups"].as_array().unwrap().len(), 2);
        let grant =
            json!({"generation":view["generation"],"expected_revision":0,"group_refs":groups});
        let code = b.decision(json!({"approve":true,"grant":grant})).await;
        let issued = body(
            b.exchange(&code, &b.verifier, CALLBACK, false)
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(issued["group_refs"], json!(groups));
        let refresh = issued["refresh_token"].as_str().unwrap();
        let rotated = body(
            server
                .backend("token")
                .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh)])
                .send()
                .await
                .unwrap(),
        )
        .await;
        let access = rotated["access_token"].as_str().unwrap();
        assert_eq!(rotated["group_refs"], json!(groups));
        assert_eq!(
            body(server.context(access).send().await.unwrap()).await["group_refs"],
            json!(groups)
        );
        assert_eq!(
            server
                .backend("revoke")
                .form(&[("token", rotated["refresh_token"].as_str().unwrap())])
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        assert_eq!(server.context(access).send().await.unwrap().status(), 401);
    }
}
