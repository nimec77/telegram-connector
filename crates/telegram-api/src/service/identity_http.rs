//! Real loopback API and issuer sockets, with disposable signing keys.

use crate::contracts::{
    ErrorCode, ErrorResponse, GrantUpdate, ReadGrant, SessionInfo, SessionKind,
};
use crate::identity::{Audience, AuthorityConfig, CredentialVerifier, SigningAlgorithm, unix_now};
use crate::service::{BrowserConfig, account_router_fixture, router};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode as IssuerStatus, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use secrecy::SecretString;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use telegram_core::operations::CancellationToken;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

const API: &str = "https://service.example/v1";
const MCP: &str = "https://mcp.example/mcp";
const CALLBACK: &str = "https://service.example/auth/callback";
const BROWSER: &str = "browser-client";
const GATEWAY: &str = "mcp-gateway";
const FIRST_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
const FIRST_PUBLIC: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
const SECOND_SEED: &str = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
const SECOND_PUBLIC: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";

struct Host {
    base: String,
    task: JoinHandle<()>,
    shutdown: CancellationToken,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn serve(listener: TcpListener, app: Router) -> Host {
    let base = format!(
        "http://{}",
        listener.local_addr().expect("loopback address")
    );
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone().cancelled_owned();
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop)
            .await
            .expect("serve test host")
    });
    Host {
        base,
        task,
        shutdown,
    }
}

struct Issuer {
    base: String,
    active: AtomicUsize,
    key_reads: AtomicUsize,
    stall_next_key_read: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    code_count: AtomicUsize,
    codes: Mutex<HashMap<String, (String, String, String)>>,
    bad_nonce: AtomicBool,
}

pub(crate) struct Fixture {
    http: Client,
    issuer: Arc<Issuer>,
    verifier: CredentialVerifier,
    api: Host,
    _issuer_socket: Host,
}

impl Fixture {
    pub(crate) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("issuer socket");
        let issuer = Arc::new(Issuer {
            base: format!("http://{}", listener.local_addr().expect("issuer address")),
            active: AtomicUsize::new(1),
            key_reads: AtomicUsize::new(0),
            stall_next_key_read: Mutex::default(),
            code_count: AtomicUsize::new(0),
            codes: Mutex::default(),
            bad_nonce: AtomicBool::new(false),
        });
        let issuer_socket = serve(
            listener,
            Router::new()
                .route("/.well-known/openid-configuration", get(discovery))
                .route("/jwks", get(jwks))
                .route("/authorize", get(authorize))
                .route("/token", post(redeem))
                .with_state(Arc::clone(&issuer)),
        );
        let verifier = CredentialVerifier::discover_loopback(AuthorityConfig {
            issuer: issuer.base.clone(),
            api_audience: API.into(),
            mcp_audience: MCP.into(),
            gateway_actor: GATEWAY.into(),
            subject_claim: Some("stable_sub".into()),
            algorithms: vec![SigningAlgorithm::EdDSA],
        })
        .await
        .expect("test discovery");
        let app = router(verifier.clone(), browser_config()).expect("auth router");
        let api = serve(
            TcpListener::bind("127.0.0.1:0").await.expect("API socket"),
            app,
        );
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .expect("test HTTP client");
        Self {
            http,
            issuer,
            verifier,
            api,
            _issuer_socket: issuer_socket,
        }
    }

    fn claims(&self, audience: &str, client_id: &str, scope: &str) -> Value {
        access_claims(&self.issuer.base, audience, client_id, scope)
    }

    pub(crate) fn read_verifier(&self) -> CredentialVerifier {
        self.verifier.clone()
    }

    pub(crate) fn direct_token(&self, audience: Audience, client: &str, scope: &str) -> String {
        let audience = match audience {
            Audience::Api => API,
            Audience::Mcp => MCP,
        };
        token(1, "1", "at+jwt", &self.claims(audience, client, scope))
    }

    pub(crate) async fn stop_api(&mut self) {
        self.api.shutdown.cancel();
        (&mut self.api.task).await.expect("stopped fixture server");
    }

    pub(crate) async fn sign_in_to(&mut self, app: Router) -> (String, String) {
        self.api = serve(
            TcpListener::bind("127.0.0.1:0").await.expect("API socket"),
            app,
        );
        let (login, authorization) = self.start_login().await;
        let callback = self.authorization(authorization).await;
        let session = get_cookie(&self.callback(&login, &callback).await, "__Host-tg_session");
        (self.api.base.clone(), session)
    }

    pub(crate) fn read_token(&self, subject: &str, delegated: bool) -> String {
        let mut claims = self.claims(API, "read-client", "telegram.read");
        claims["stable_sub"] = json!(subject);
        if delegated {
            claims["act"] = json!({"sub": GATEWAY, "iss": self.issuer.base});
        }
        token(1, "1", "at+jwt", &claims)
    }

    pub(crate) fn send_token(&self, subject: &str, client: &str) -> String {
        let mut claims = self.claims(API, client, "telegram.send");
        claims["stable_sub"] = json!(subject);
        token(1, "1", "at+jwt", &claims)
    }

    async fn bearer(&self, token: &str) -> reqwest::Response {
        self.http
            .get(format!("{}/v1/session", self.api.base))
            .bearer_auth(token)
            .header("x-owner-id", "forged-owner")
            .header("x-client-id", "forged-client")
            .send()
            .await
            .expect("bearer request")
    }

    async fn start_login(&self) -> (String, Url) {
        let response = self
            .http
            .get(format!("{}/auth/start", self.api.base))
            .send()
            .await
            .expect("login start");
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        let cookie = get_cookie(&response, "__Host-tg_login");
        let location = Url::parse(
            response.headers()[header::LOCATION]
                .to_str()
                .expect("authorization URL"),
        )
        .expect("absolute authorization URL");
        assert!(
            location
                .query_pairs()
                .any(|(name, value)| name == "code_challenge_method" && value == "S256")
        );
        assert!(
            location
                .query_pairs()
                .all(|(name, _)| name != "code_verifier")
        );
        (cookie, location)
    }

    async fn authorization(&self, url: Url) -> Url {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .expect("issuer authorization");
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        Url::parse(
            response.headers()[header::LOCATION]
                .to_str()
                .expect("callback URL"),
        )
        .expect("absolute callback URL")
    }

    async fn callback(&self, cookie: &str, upstream: &Url) -> reqwest::Response {
        self.http
            .get(format!(
                "{}/auth/callback?{}",
                self.api.base,
                upstream.query().expect("callback query")
            ))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .expect("callback request")
    }
}

pub(crate) fn browser_config() -> BrowserConfig {
    BrowserConfig {
        client_id: BROWSER.into(),
        client_secret: SecretString::from("secret + value"),
        callback_url: Url::parse(CALLBACK).expect("public callback URL"),
    }
}

fn bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|byte| {
            u8::from_str_radix(std::str::from_utf8(byte).expect("ASCII hex"), 16).expect("hex byte")
        })
        .collect()
}

fn token(key: usize, kid: &str, typ: &str, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(kid.into());
    header.typ = Some(typ.into());
    let mut pkcs8 = bytes("302e020100300506032b657004220420");
    pkcs8.extend(bytes(if key == 1 { FIRST_SEED } else { SECOND_SEED }));
    encode(&header, claims, &EncodingKey::from_ed_der(&pkcs8)).expect("sign test credential")
}

fn access_claims(issuer: &str, audience: &str, client_id: &str, scope: &str) -> Value {
    let now = unix_now().expect("test time");
    json!({
        "iss": issuer, "sub": "api-pairwise", "stable_sub": "same-user", "aud": audience,
        "exp": now + 120, "iat": now, "jti": "test-token", "client_id": client_id, "scope": scope
    })
}

async fn discovery(State(issuer): State<Arc<Issuer>>) -> Json<Value> {
    Json(json!({
        "issuer": issuer.base, "jwks_uri": format!("{}/jwks", issuer.base),
        "authorization_endpoint": format!("{}/authorize", issuer.base),
        "token_endpoint": format!("{}/token", issuer.base)
    }))
}

async fn jwks(State(issuer): State<Arc<Issuer>>) -> Json<Value> {
    issuer.key_reads.fetch_add(1, Ordering::Relaxed);
    let stall = issuer.stall_next_key_read.lock().unwrap().take();
    if let Some(started) = stall {
        started.send(()).expect("waiting for the refresh");
        return std::future::pending().await;
    }
    let active = issuer.active.load(Ordering::Relaxed);
    let public = if active == 1 {
        FIRST_PUBLIC
    } else {
        SECOND_PUBLIC
    };
    Json(json!({"keys": [{
        "kty": "OKP", "crv": "Ed25519", "use": "sig", "alg": "EdDSA",
        "kid": active.to_string(), "x": URL_SAFE_NO_PAD.encode(bytes(public))
    }]}))
}

async fn authorize(
    State(issuer): State<Arc<Issuer>>,
    Query(values): Query<BTreeMap<String, String>>,
) -> Response {
    if values.get("client_id").map(String::as_str) != Some(BROWSER)
        || values.get("redirect_uri").map(String::as_str) != Some(CALLBACK)
        || values.get("resource").map(String::as_str) != Some(API)
        || !matches!(
            values.get("scope").map(String::as_str),
            Some("openid telegram.link" | "openid telegram.link telegram.read")
        )
    {
        return IssuerStatus::BAD_REQUEST.into_response();
    }
    let code = format!(
        "login-{}",
        issuer.code_count.fetch_add(1, Ordering::Relaxed)
    );
    issuer.codes.lock().expect("issuer state").insert(
        code.clone(),
        (
            values["nonce"].clone(),
            values["code_challenge"].clone(),
            values["scope"].trim_start_matches("openid ").to_owned(),
        ),
    );
    let mut url = Url::parse(CALLBACK).expect("public callback");
    url.query_pairs_mut().extend_pairs([
        ("iss", issuer.base.as_str()),
        ("code", code.as_str()),
        ("state", &values["state"]),
    ]);
    Redirect::to(url.as_str()).into_response()
}

async fn redeem(
    State(issuer): State<Arc<Issuer>>,
    headers: HeaderMap,
    Form(values): Form<BTreeMap<String, String>>,
) -> Response {
    let credentials = format!(
        "Basic {}",
        STANDARD.encode("browser-client:secret+%2B+value")
    );
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        != Some(credentials.as_str())
        || values.get("grant_type").map(String::as_str) != Some("authorization_code")
        || values.get("redirect_uri").map(String::as_str) != Some(CALLBACK)
        || values.get("resource").map(String::as_str) != Some(API)
    {
        return IssuerStatus::BAD_REQUEST.into_response();
    }
    let grant = issuer
        .codes
        .lock()
        .expect("issuer state")
        .remove(&values["code"]);
    let Some((nonce, challenge, scope)) = grant else {
        return IssuerStatus::BAD_REQUEST.into_response();
    };
    if URL_SAFE_NO_PAD.encode(Sha256::digest(values["code_verifier"].as_bytes())) != challenge {
        return IssuerStatus::BAD_REQUEST.into_response();
    }
    let now = unix_now().expect("test time");
    let id = json!({
        "iss": issuer.base, "sub": "browser-pairwise", "stable_sub": "same-user", "aud": BROWSER,
        "iat": now, "exp": now + 60,
        "nonce": if issuer.bad_nonce.load(Ordering::Relaxed) { "wrong" } else { &nonce }
    });
    Json(json!({
        "id_token": token(1, "1", "JWT", &id),
        "access_token": token(1, "1", "at+jwt", &access_claims(&issuer.base, API, BROWSER, &scope)),
        "token_type": "Bearer"
    }))
    .into_response()
}

fn get_cookie(response: &reqwest::Response, name: &str) -> String {
    let raw = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .expect("expected response cookie");
    assert!(raw.contains("; Path=/; Secure; HttpOnly; SameSite=Lax"));
    raw.split(';').next().expect("cookie pair").to_owned()
}

async fn expect_error(response: reqwest::Response, status: StatusCode, code: ErrorCode) {
    assert_eq!(response.status(), status, "error response status");
    let error: ErrorResponse = response.json().await.expect("safe error body");
    assert_eq!(error.error.code, code);
}

#[tokio::test]
async fn service_binds_credentials_to_verified_issuer_audience_and_client() {
    let fixture = Fixture::start().await;
    let mut claims = fixture.claims(API, "signed-client", "telegram.read");
    let bearer = token(1, "1", "at+jwt", &claims);
    let session: SessionInfo = fixture
        .bearer(&bearer)
        .await
        .error_for_status()
        .expect("authorized session")
        .json()
        .await
        .expect("session");
    assert_eq!(session.client_id, "signed-client");
    assert_eq!(session.kind, SessionKind::Direct);
    assert!(session.csrf_token.is_none());
    assert_eq!(
        fixture
            .http
            .get(format!("{}/readyz", fixture.api.base))
            .send()
            .await
            .expect("ready")
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture
            .http
            .get(format!("{}/v1/session", fixture.api.base))
            .header("X-Owner-Id", "same-user")
            .send()
            .await
            .expect("no credentials")
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let missing = fixture
        .http
        .get(format!("{}/v1/session", fixture.api.base))
        .send()
        .await
        .expect("missing credential response");
    assert_eq!(
        missing.headers()[header::WWW_AUTHENTICATE],
        "Bearer resource_metadata=\"https://service.example/.well-known/oauth-protected-resource/v1\""
    );
    let resource: Value = fixture
        .http
        .get(format!(
            "{}/.well-known/oauth-protected-resource/v1",
            fixture.api.base
        ))
        .send()
        .await
        .expect("protected resource metadata")
        .error_for_status()
        .expect("metadata route")
        .json()
        .await
        .expect("metadata JSON");
    assert_eq!(resource["resource"], API);
    assert_eq!(
        resource["authorization_servers"],
        json!([fixture.issuer.base])
    );
    let provider_only = fixture.claims(MCP, "signed-client", "telegram.read");
    let mcp_bearer = token(1, "1", "at+jwt", &provider_only);
    fixture
        .verifier
        .verify(&SecretString::from(mcp_bearer.clone()), &Audience::Mcp)
        .await
        .expect("MCP audience");
    for invalid in [
        "A".repeat(43),
        mcp_bearer,
        token(2, "1", "at+jwt", &claims),
        token(1, "1", "JWT", &claims),
        {
            claims["aud"] = json!([API, MCP]);
            token(1, "1", "at+jwt", &claims)
        },
        {
            claims["aud"] = json!(API);
            claims["iss"] = json!("https://foreign.example");
            token(1, "1", "at+jwt", &claims)
        },
        {
            claims["iss"] = json!(fixture.issuer.base);
            claims["exp"] = json!(unix_now().expect("time") - 1);
            token(1, "1", "at+jwt", &claims)
        },
    ] {
        expect_error(
            fixture.bearer(&invalid).await,
            StatusCode::UNAUTHORIZED,
            ErrorCode::Unauthenticated,
        )
        .await;
    }
}

#[tokio::test]
async fn concurrent_reads_share_an_expired_signing_key_refresh() {
    let fixture = Fixture::start().await;
    let token = SecretString::from(fixture.direct_token(Audience::Api, "reader", "telegram.read"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();

    // Poll both reads in the same task before the loopback issuer can reply.
    let (first, second) = tokio::join!(
        biased;
        fixture.verifier.verify(&token, &Audience::Api),
        fixture.verifier.verify(&token, &Audience::Api),
    );
    first.expect("refresh owner verifies");
    second.expect("concurrent reader waits for the same keys");
    assert_eq!(fixture.issuer.key_reads.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn queued_reads_share_a_refresh_timeout_and_a_later_request_can_retry() {
    use crate::identity::AuthError;

    let fixture = Fixture::start().await;
    let token = SecretString::from(fixture.direct_token(Audience::Api, "reader", "telegram.read"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();

    let (started, stalled) = tokio::sync::oneshot::channel();
    *fixture.issuer.stall_next_key_read.lock().unwrap() = Some(started);
    let verify = || fixture.verifier.verify(&token, &Audience::Api);
    let reads = async { tokio::join!(biased; verify(), verify()) };
    tokio::pin!(reads);
    tokio::select! {
        result = stalled => result.expect("issuer received the refresh"),
        _ = &mut reads => panic!("expected an in-flight refresh"),
    }
    // The HTTP timeout and retry interval both elapse while the second read waits.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::time::resume();
    let (first, second) = reads.await;
    assert!(matches!(first, Err(AuthError::Unavailable)));
    assert!(matches!(second, Err(AuthError::Unavailable)));
    assert_eq!(fixture.issuer.key_reads.load(Ordering::Relaxed), 2);

    verify().await.expect("a new request can refresh the keys");
    assert_eq!(fixture.issuer.key_reads.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn service_reloads_rotated_keys_once_and_limits_unknown_id_refreshes() {
    let fixture = Fixture::start().await;
    assert_eq!(fixture.issuer.key_reads.load(Ordering::Relaxed), 1);
    let claims = fixture.claims(API, "signed-client", "telegram.read");
    fixture.issuer.active.store(2, Ordering::Relaxed);
    assert_eq!(
        fixture
            .bearer(&token(2, "2", "at+jwt", &claims))
            .await
            .status(),
        StatusCode::OK
    );
    for kid in ["old", "1", "fake", "unknown"] {
        assert_eq!(
            fixture
                .bearer(&token(2, kid, "at+jwt", &claims))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(fixture.issuer.key_reads.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn service_accepts_only_narrow_delegation_and_requires_browser_for_mutations() {
    let fixture = Fixture::start().await;
    let mut claims = fixture.claims(API, "originator", "telegram.read telegram.send");
    claims["act"] = json!({"sub": GATEWAY, "iss": fixture.issuer.base});
    let bearer = token(1, "1", "at+jwt", &claims);
    let session: SessionInfo = fixture
        .bearer(&bearer)
        .await
        .error_for_status()
        .expect("delegated session")
        .json()
        .await
        .expect("session");
    assert_eq!(session.client_id, "originator");
    assert_eq!(session.kind, SessionKind::Delegated);
    let mutation = fixture
        .http
        .delete(format!("{}/v1/session", fixture.api.base))
        .bearer_auth(&bearer)
        .header("x-owner-id", "same-user")
        .header("x-csrf-token", "forged")
        .send()
        .await
        .expect("mutation");
    expect_error(mutation, StatusCode::FORBIDDEN, ErrorCode::Forbidden).await;
    claims["scope"] = json!("telegram.read telegram.link");
    expect_error(
        fixture.bearer(&token(1, "1", "at+jwt", &claims)).await,
        StatusCode::FORBIDDEN,
        ErrorCode::Forbidden,
    )
    .await;
    claims["act"] = json!({"sub": "foreign-actor"});
    expect_error(
        fixture.bearer(&token(1, "1", "at+jwt", &claims)).await,
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
    )
    .await;
}

#[tokio::test]
async fn browser_flow_binds_cookie_state_pkce_nonce_and_csrf() {
    let fixture = Fixture::start().await;
    let (pending, authorization) = fixture.start_login().await;
    let callback = fixture.authorization(authorization).await;
    let mut bad_state = callback.clone();
    bad_state.set_query(Some("state=invalid&code=invalid"));
    expect_error(
        fixture.callback(&pending, &bad_state).await,
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
    )
    .await;
    let signed_in = fixture.callback(&pending, &callback).await;
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    let session = get_cookie(&signed_in, "__Host-tg_session");
    assert_eq!(
        fixture.callback(&pending, &callback).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let session_url = format!("{}/v1/session", fixture.api.base);
    let info: SessionInfo = fixture
        .http
        .get(&session_url)
        .header(header::COOKIE, &session)
        .send()
        .await
        .expect("browser session")
        .error_for_status()
        .expect("valid cookie")
        .json()
        .await
        .expect("session info");
    assert_eq!(info.kind, SessionKind::BrowserOwner);
    let csrf = info.csrf_token.expect("browser session CSRF");
    let logout = || {
        fixture
            .http
            .delete(&session_url)
            .header(header::COOKIE, &session)
    };
    assert_eq!(
        logout().send().await.expect("without CSRF").status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        logout()
            .header("origin", "https://foreign.example")
            .header("x-csrf-token", &csrf)
            .send()
            .await
            .expect("foreign origin")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        logout()
            .header("origin", "https://service.example")
            .header("x-csrf-token", csrf)
            .send()
            .await
            .expect("logout")
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture
            .http
            .get(&session_url)
            .header(header::COOKIE, &session)
            .send()
            .await
            .expect("retired cookie")
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let (pending, mut authorization) = fixture.start_login().await;
    let pairs: Vec<_> = authorization
        .query_pairs()
        .into_owned()
        .filter(|(name, _)| name != "code_challenge")
        .collect();
    authorization.set_query(None);
    authorization
        .query_pairs_mut()
        .extend_pairs(pairs)
        .append_pair("code_challenge", "wrong");
    let callback = fixture.authorization(authorization).await;
    assert_eq!(
        fixture.callback(&pending, &callback).await.status(),
        StatusCode::UNAUTHORIZED
    );

    fixture.issuer.bad_nonce.store(true, Ordering::Relaxed);
    let (pending, authorization) = fixture.start_login().await;
    let callback = fixture.authorization(authorization).await;
    assert_eq!(
        fixture.callback(&pending, &callback).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

async fn browser_read_version(
    fixture: &Fixture,
    cookie: &str,
    path: &str,
) -> reqwest::header::HeaderValue {
    let response = fixture
        .http
        .get(format!("{}{path}", fixture.api.base))
        .header(header::COOKIE, cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("browser read")
        .error_for_status()
        .expect("authorized read");
    response
        .headers()
        .get("x-telegram-read-version")
        .expect("read version")
        .clone()
}

#[tokio::test]
async fn browser_grant_update_rejects_prior_generation_at_the_same_revision() {
    let root = tempfile::tempdir().expect("private account root");
    let mut fixture = Fixture::start().await;
    let (app, store) = account_router_fixture(
        fixture.verifier.clone(),
        browser_config(),
        serde_json::from_value(json!({
            "data_root":root.path(),"telegram":{"api_id":1,"api_hash":"fixture"},
            "registered_clients":[BROWSER,"reader"],"eligible_channels":["42"]
        }))
        .expect("hosted configuration"),
    )
    .await
    .expect("hosted router");
    fixture.api = serve(
        TcpListener::bind("127.0.0.1:0").await.expect("API socket"),
        app,
    );
    let (pending, authorization) = fixture.start_login().await;
    assert!(
        authorization.query_pairs().any(|(name, value)| {
            name == "scope" && value == "openid telegram.link telegram.read"
        })
    );
    let callback = fixture.authorization(authorization).await;
    let signed_in = fixture.callback(&pending, &callback).await;
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    assert_eq!(signed_in.headers()[header::LOCATION], "/account");
    let session = get_cookie(&signed_in, "__Host-tg_session");
    let info: SessionInfo = fixture
        .http
        .get(format!("{}/v1/session", fixture.api.base))
        .header(header::COOKIE, &session)
        .send()
        .await
        .expect("browser session")
        .json()
        .await
        .expect("session info");
    let csrf = info.csrf_token.expect("browser session CSRF");
    let first = store
        .start(&fixture.issuer.base, "same-user")
        .await
        .expect("first account generation");
    store.activate(&first, 1).await.expect("first active link");
    let first_version = browser_read_version(&fixture, &session, "/v1/channels").await;

    let url = format!("{}/v1/account/grants/reader", fixture.api.base);
    let get = || async {
        fixture
            .http
            .get(&url)
            .header(header::COOKIE, &session)
            .send()
            .await
            .expect("read grant")
            .error_for_status()
            .expect("current grant")
            .json::<Value>()
            .await
            .expect("grant response")
    };
    let first_grant = get().await;
    assert_eq!(first_grant["revision"], 0);
    let account: Value = fixture
        .http
        .get(format!("{}/v1/account", fixture.api.base))
        .header(header::COOKIE, &session)
        .send()
        .await
        .expect("account status")
        .json()
        .await
        .expect("account status JSON");
    assert_eq!(account["generation"], first_grant["generation"]);
    let proposal = json!({
        "expected_revision":0,"read":{"kind":"channels","channel_ids":["42"]},
        "send_enabled":false
    });
    let mut stale = proposal.clone();
    stale["generation"] = json!(
        first_grant["generation"]
            .as_str()
            .expect("first generation")
    );
    let unlink = fixture
        .http
        .delete(format!("{}/v1/account/link", fixture.api.base))
        .header(header::COOKIE, &session)
        .header(header::ORIGIN, "https://service.example")
        .header("x-csrf-token", &csrf)
        .send()
        .await
        .expect("unlink");
    assert_eq!(unlink.status(), StatusCode::OK);
    let second = store
        .start(&fixture.issuer.base, "same-user")
        .await
        .expect("replacement generation");
    store.activate(&second, 1).await.expect("replacement link");
    let second_version = browser_read_version(&fixture, &session, "/v1/channels").await;
    assert_ne!(first_version, second_version);
    let second_grant = get().await;
    assert_eq!(second_grant["revision"], 0);

    let put = |body: &Value| {
        fixture
            .http
            .put(&url)
            .header(header::COOKIE, &session)
            .header(header::ORIGIN, "https://service.example")
            .header("x-csrf-token", &csrf)
            .json(body)
            .send()
    };
    expect_error(
        put(&stale).await.expect("stale update"),
        StatusCode::CONFLICT,
        ErrorCode::Conflict,
    )
    .await;
    assert_eq!(get().await, second_grant);
    assert_ne!(first_grant["generation"], second_grant["generation"]);
    assert!(second_grant["generation"].is_string());
    expect_error(
        put(&proposal).await.expect("missing generation"),
        StatusCode::BAD_REQUEST,
        ErrorCode::InvalidRequest,
    )
    .await;
    let mut current = proposal;
    current["generation"] = second_grant["generation"].clone();
    let updated: Value = put(&current)
        .await
        .expect("current update")
        .error_for_status()
        .expect("current grant updated")
        .json()
        .await
        .expect("updated grant");
    assert_eq!(updated["generation"], second_grant["generation"]);
    assert_eq!(updated["revision"], 1);
    assert_eq!(updated["read"], current["read"]);
    store
        .update_grant(
            &second,
            BROWSER,
            GrantUpdate {
                expected_revision: 0,
                read: ReadGrant::Channels(vec!["42".into()]),
                send_enabled: false,
            },
        )
        .await
        .expect("browser read grant");
    let empty_range = "/v1/channels/42/messages?after_id=7&through_id=7";
    let revised = browser_read_version(&fixture, &session, empty_range).await;
    assert_ne!(revised, second_version);
    assert_eq!(
        revised,
        browser_read_version(&fixture, &session, empty_range).await
    );
    expect_error(
        put(&current).await.expect("stale revision"),
        StatusCode::CONFLICT,
        ErrorCode::Conflict,
    )
    .await;
}

impl Fixture {
    pub(crate) fn group_token(&self, client: &str, scope: &str, extra: Value) -> String {
        let mut claims = self.claims(API, client, scope);
        for (name, value) in extra.as_object().expect("claim overrides") {
            claims[name] = value.clone();
        }
        token(1, "1", "at+jwt", &claims)
    }
}

#[tokio::test]
async fn group_send_scope_is_direct_only() {
    let issuer = Fixture::start().await;
    let verifier = issuer.read_verifier();
    let scope = "telegram.group_send";
    let verify = |extra: Value, scope: &str, audience| {
        let verifier = verifier.clone();
        let token = SecretString::from(issuer.group_token("writer", scope, extra));
        async move { verifier.verify(&token, &audience).await }
    };
    let identity = verify(json!({}), scope, Audience::Api)
        .await
        .expect("direct API token");
    assert_eq!(
        serde_json::to_value(identity.scopes()).unwrap(),
        json!([scope])
    );
    for (extra, scopes, audience) in [
        (json!({"aud":MCP}), scope, Audience::Api),
        (json!({"aud":MCP}), scope, Audience::Mcp),
        (json!({"exp":1}), scope, Audience::Api),
        (json!({"act":{"sub":GATEWAY}}), scope, Audience::Api),
        (
            json!({}),
            "telegram.read telegram.group_send",
            Audience::Api,
        ),
        (
            json!({}),
            "telegram.group_send telegram.link",
            Audience::Api,
        ),
        (
            json!({}),
            "telegram.send telegram.group_send",
            Audience::Api,
        ),
    ] {
        assert!(verify(extra, scopes, audience).await.is_err());
    }
}
