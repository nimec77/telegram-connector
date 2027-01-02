//! Separate trust boundary for a first-party Telegram client and restricted backends.

mod browser;
mod eligibility;
pub(super) mod join_ledger;
mod joins;
mod locators;
mod login;
mod owner;
pub(super) mod store;
pub(super) mod tokens;
mod transactions;

use super::accounts::{Hosted, HostedConfig};
use super::{ApiError, Authentication, ServiceState};
use crate::contracts::ErrorCode;
use axum::extract::DefaultBodyLimit;
use axum::http::HeaderValue;
use axum::routing::{get, post};
use axum::{Router, middleware};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use telegram_core::telegram::types::Username;
use tokio::sync::Semaphore;
use url::Url;

const OWNER: &str = "telegram-owner";
pub(super) const ELIGIBILITY_PATH: &str = "/v1/telegram/writer-eligibility";
pub(super) const MEMBERSHIPS_PATH: &str = "/v1/telegram/group-memberships";
pub(super) const JOIN_INTENTS_PATH: &str = "/v1/telegram/group-join-intents";
pub(super) const JOIN_STATUS_PATH: &str = "/v1/telegram/group-join-status";

/// Confidential backends and the canonical origin of the direct-mode account UI.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramAuthConfig {
    public_origin: String,
    #[serde(deserialize_with = "clients")]
    clients: HashMap<String, Registration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    name: String,
    redirect_uri: String,
    secret_env: String,
    #[serde(default, deserialize_with = "locators::group_usernames")]
    group_usernames: HashMap<String, Username>,
    #[serde(default)]
    membership_dialog_discovery: bool,
    #[serde(default)]
    membership_joined_groups: bool,
    #[serde(default)]
    membership_discovery_diagnostics: bool,
    #[serde(default)]
    join_groups: Vec<String>,
}

fn clients<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<HashMap<String, Registration>, D::Error> {
    use serde::de::{Error as _, MapAccess, Visitor};
    struct Clients;
    impl<'de> Visitor<'de> for Clients {
        type Value = HashMap<String, Registration>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique backend registrations")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = HashMap::new();
            while let Some((id, entry)) = map.next_entry()? {
                if result.insert(id, entry).is_some() {
                    return Err(A::Error::custom("duplicate client"));
                }
            }
            Ok(result)
        }
    }
    d.deserialize_map(Clients)
}

struct Backend {
    name: String,
    redirect_uri: String,
    secret: SecretString,
    group_usernames: HashMap<String, Username>,
    membership_dialog_discovery: bool,
    membership_joined_groups: bool,
    membership_discovery_diagnostics: bool,
    join_groups: Vec<String>,
}

pub(super) struct Direct {
    open: login::Open,
    pending: Arc<Semaphore>,
    #[cfg(test)]
    groups: Option<std::collections::BTreeMap<String, String>>,
    memory: std::sync::Mutex<browser::Memory>,
    origin: String,
    clients: HashMap<String, Backend>,
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}
fn forbidden() -> ApiError {
    ApiError::new(ErrorCode::Forbidden)
}
fn unauthenticated() -> ApiError {
    ApiError::new(ErrorCode::Unauthenticated)
}
fn limited() -> ApiError {
    ApiError::new(ErrorCode::RateLimited)
}
fn conflict() -> ApiError {
    ApiError::new(ErrorCode::Conflict)
}

fn https(value: &str) -> Result<Url, ApiError> {
    let url = Url::parse(value).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || value.contains(['*', '\\', '@'])
        || value.to_ascii_lowercase().contains("%2a")
        || value.bytes().any(|b| !b.is_ascii_graphic())
    {
        return Err(invalid());
    }
    Ok(url)
}

impl TelegramAuthConfig {
    fn validate(
        self,
        config: &HostedConfig,
        lookup: impl Fn(&str) -> Option<SecretString>,
    ) -> Result<Direct, ApiError> {
        if https(&self.public_origin)?.origin().ascii_serialization() != self.public_origin
            || self.clients.is_empty()
            || self.clients.len() != config.registered_clients.len()
            || self.clients.len() != config.group_text_clients.len()
            || !config.discovery_clients.is_empty()
            || !config.author_avatar_clients.is_empty()
            || config
                .eligible_channels
                .as_ref()
                .is_some_and(|channels| !channels.is_empty())
        {
            return Err(invalid());
        }
        locators::validate(&self.clients, config)?;
        let mut clients = HashMap::<String, Backend>::new();
        for (id, mut reg) in self.clients {
            if id == OWNER
                || !config.registered_clients.contains(&id)
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                || reg.name.trim().is_empty()
                || reg.name.len() > 128
                || reg.name.chars().any(char::is_control)
                || reg.secret_env.is_empty()
                || !reg
                    .secret_env
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                || matches!(
                    reg.secret_env.as_str(),
                    "TELEGRAM_API_OIDC_SECRET" | "TELEGRAM_API_GROUP_SEND_KEY"
                )
                || https(&reg.redirect_uri)?.as_str() != reg.redirect_uri
            {
                return Err(invalid());
            }
            let secret = lookup(&reg.secret_env).ok_or_else(invalid)?;
            let value = secret.expose_secret();
            if !(32..=512).contains(&value.len())
                || !value.bytes().all(|b| b.is_ascii_graphic() && b != b':')
                || clients
                    .values()
                    .any(|other| other.secret.expose_secret() == value)
                || config
                    .group_send_key
                    .as_ref()
                    .is_some_and(|key| key.expose_secret() == value)
                || config
                    .telegram
                    .api_hash
                    .as_ref()
                    .is_some_and(|hash| hash.expose_secret() == value)
            {
                return Err(invalid());
            }
            reg.group_usernames
                .retain(|target, _| config.group_send_allowed(&id, target));
            reg.join_groups.sort_unstable();
            if reg.join_groups.len() > 20
                || reg.join_groups.windows(2).any(|pair| pair[0] == pair[1])
                || reg
                    .join_groups
                    .iter()
                    .any(|group| !reg.group_usernames.contains_key(group))
            {
                return Err(invalid());
            }
            clients.insert(
                id,
                Backend {
                    name: reg.name,
                    redirect_uri: reg.redirect_uri,
                    secret,
                    group_usernames: reg.group_usernames,
                    membership_dialog_discovery: reg.membership_dialog_discovery,
                    membership_joined_groups: reg.membership_joined_groups,
                    membership_discovery_diagnostics: reg.membership_dialog_discovery
                        && reg.membership_discovery_diagnostics,
                    join_groups: reg.join_groups,
                },
            );
        }
        Ok(Direct {
            #[cfg(test)]
            groups: None,
            open: login::open,
            pending: Arc::new(Semaphore::new(128)),
            memory: Default::default(),
            origin: self.public_origin,
            clients,
        })
    }
}

fn state(hosted: Arc<Hosted>, auth: Direct) -> Arc<ServiceState> {
    Arc::new(ServiceState {
        auth: Authentication::Telegram(Box::new(auth)),
        admission: Semaphore::new(hosted.config.max_in_flight),
        bearer_challenge: HeaderValue::from_static("Bearer"),
        hosted: Some(hosted),
    })
}

#[cfg(test)]
pub(super) fn test_state(hosted: Arc<Hosted>) -> Arc<ServiceState> {
    state(
        hosted,
        Direct {
            #[cfg(test)]
            groups: None,
            open: login::open,
            pending: Arc::new(Semaphore::new(128)),
            memory: Default::default(),
            origin: "https://api.example".into(),
            clients: HashMap::new(),
        },
    )
}

pub(super) fn router(state: Arc<ServiceState>) -> Router {
    use axum::http::header;
    use axum::routing::delete;
    browser::watch(&state);
    Router::new()
        .route("/account", get(browser::page))
        .route(
            "/account.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("telegram_auth/account.js"),
                )
            }),
        )
        .route(
            "/account.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("telegram_auth/account.css"),
                )
            }),
        )
        .route("/auth/telegram/start", get(transactions::start))
        .route(
            "/account/join",
            get(|| async { axum::response::Html(include_str!("telegram_auth/join.html")) }),
        )
        .route(
            "/account/join.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("telegram_auth/join.js"),
                )
            }),
        )
        .route(JOIN_INTENTS_PATH, post(joins::create))
        .route(JOIN_STATUS_PATH, post(joins::status))
        .route("/v1/telegram/group-join-review", post(joins::review))
        .route("/v1/telegram/group-join-decision", post(joins::decide))
        .route("/v1/telegram/transactions", post(transactions::create))
        .route(ELIGIBILITY_PATH, post(eligibility::check))
        .route(MEMBERSHIPS_PATH, post(eligibility::memberships))
        .route(
            "/v1/telegram/login",
            get(login::inspect)
                .post(login::start)
                .delete(browser::cancel),
        )
        .route("/v1/telegram/login/code", post(login::code))
        .route("/v1/telegram/login/password", post(login::password))
        .route("/v1/telegram/retain", post(owner::retain))
        .route("/v1/telegram/decision", post(transactions::decision))
        .route("/v1/telegram/token", post(transactions::exchange))
        .route("/v1/telegram/revoke", post(transactions::revoke))
        .route("/v1/session", get(owner::session).delete(browser::logout))
        .route("/v1/account", get(owner::account))
        .route("/v1/account/groups", get(owner::groups))
        .route("/v1/account/link", delete(owner::unlink))
        .route(
            "/v1/account/group-send-grants/{client}",
            get(owner::grant).put(owner::remove),
        )
        .route("/readyz", get(super::ready))
        .route(
            "/v1/group-sends/context",
            get(super::group_send_grants::context),
        )
        .route("/v1/group-sends", post(super::group_sends::post))
        .route(
            "/v1/group-sends/{operation_id}",
            get(super::group_sends::lookup),
        )
        .layer(DefaultBodyLimit::max(super::MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            super::admit,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            super::private_response,
        ))
        .with_state(state)
}

/// Serve only the native owner login and restricted personal writer behind a trusted HTTPS edge.
///
/// # Errors
/// Returns a fixed diagnostic for invalid registration, inaccessible storage or listener failure.
pub async fn serve_direct(
    listener: tokio::net::TcpListener,
    auth: TelegramAuthConfig,
    config: HostedConfig,
    shutdown_signal: impl Future<Output = ()> + Send + 'static,
) -> Result<(), &'static str> {
    let timeout = Duration::from_secs(config.events.stalled_write_seconds);
    let auth = auth
        .validate(&config, |name| {
            std::env::var(name).ok().map(SecretString::from)
        })
        .map_err(|_| "Invalid hosted API authentication configuration")?;
    let hosted = Hosted::open_direct(config)
        .await
        .map_err(|_| "Could not initialize the hosted account service")?;
    tokens::recover(&hosted)
        .await
        .map_err(|_| "Could not recover writer credentials")?;
    let state = state(Arc::clone(&hosted), auth);
    super::shutdown::serve(
        listener,
        router(state),
        timeout,
        Some(hosted),
        shutdown_signal,
    )
    .await
    .map_err(|_| "Hosted API listener failed")
}

#[cfg(test)]
mod tests;
