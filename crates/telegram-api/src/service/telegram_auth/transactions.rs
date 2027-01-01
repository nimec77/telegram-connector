//! One-time, client-bound decisions. Only the confidential exchange returns credentials.

use super::browser::WINDOW;
use super::{
    ApiError, Direct, ServiceState, conflict, forbidden, invalid, limited, owner, tokens,
    unauthenticated,
};
use crate::contracts::telegram_auth::{Decision, Exchange, Purpose, Revoke, Transaction};
use crate::contracts::{ErrorCode, GroupSendGrant};
use crate::service::accounts::positive_channel_id;
use crate::service::browser_auth::{random_value, same_token};
use crate::service::{json_error, single_header};
use axum::Json;
use axum::extract::rejection::{FormRejection, JsonRejection, QueryRejection};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

pub(super) const WRITER: &str = "identity telegram.group_send";

#[derive(Clone)]
pub(super) struct Handoff {
    pub client: String,
    pub expected: Option<i64>,
    pub scope: String,
    pub persistent: bool,
    pub expires: Instant,
    state: String,
    challenge: String,
}

pub(super) struct Code {
    pub expires: Instant,
    pub subject: String,
    client: String,
    challenge: String,
    generation: String,
    retained: bool,
    persistent: bool,
    grant: Option<GroupSendGrant>,
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub(super) fn opaque(value: &str) -> bool {
    value.len() == 43 && URL_SAFE_NO_PAD.decode(value).is_ok_and(|b| b.len() == 32)
}

impl Direct {
    pub(super) fn authenticate(&self, headers: &HeaderMap) -> Result<String, ApiError> {
        if headers.contains_key(header::COOKIE) || headers.contains_key(header::ORIGIN) {
            return Err(unauthenticated());
        }
        let (scheme, encoded) = single_header(headers, header::AUTHORIZATION)
            .and_then(|v| v.split_once(' '))
            .ok_or_else(unauthenticated)?;
        if !scheme.eq_ignore_ascii_case("Basic") || encoded.len() > 2048 {
            return Err(unauthenticated());
        }
        let raw = STANDARD.decode(encoded).map_err(|_| unauthenticated())?;
        let (client, supplied) = std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| s.split_once(':'))
            .ok_or_else(unauthenticated)?;
        let registration = self.clients.get(client).ok_or_else(unauthenticated)?;
        use secrecy::ExposeSecret as _;
        if !same_token(registration.secret.expose_secret(), supplied) {
            return Err(unauthenticated());
        }
        Ok(client.to_owned())
    }
}

pub(super) async fn create(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<Transaction>, JsonRejection>,
) -> Result<Response, ApiError> {
    let direct = state.direct()?;
    let client = direct.authenticate(&headers)?;
    let Json(request) = body.map_err(json_error)?;
    let persistent = headers.contains_key("prefer");
    if persistent
        && (single_header(&headers, header::HeaderName::from_static("prefer"))
            != Some("persistent-session")
            || !matches!(request.purpose, Purpose::SignIn)
            || request.scope != "identity")
    {
        return Err(invalid());
    }
    let expected = match (request.purpose, request.expected_telegram_user_id) {
        (Purpose::Connect, Some(id)) => Some(positive_channel_id(&id).ok_or_else(invalid)?),
        (Purpose::SignIn, None) => None,
        _ => return Err(invalid()),
    };
    if request.redirect_uri != direct.clients[&client].redirect_uri
        || request.code_challenge_method != "S256"
        || !opaque(&request.code_challenge)
        || !(43..=128).contains(&request.state.len())
        || !request
            .state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || !matches!(request.scope.as_str(), "identity" | WRITER)
    {
        return Err(invalid());
    }
    if request.scope == WRITER && !state.hosted()?.config.writer_enabled(&client) {
        return Err(forbidden());
    }
    let reference = random_value()?;
    let mut memory = direct.memory()?;
    if memory.requests.len() >= 128 || memory.states.len() >= 2048 {
        return Err(limited());
    }
    let key = digest(&format!("{client}:{}", request.state));
    if memory.states.contains_key(&key) {
        return Err(invalid());
    }
    let expires = Instant::now() + WINDOW;
    memory.states.insert(key, expires + Duration::from_secs(60));
    memory.requests.insert(
        reference.clone(),
        Handoff {
            client,
            expected,
            scope: request.scope,
            persistent,
            expires,
            state: request.state,
            challenge: request.code_challenge,
        },
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "authorization_url":format!("{}/auth/telegram/start?request={reference}",direct.origin),
            "expires_in":WINDOW.as_secs()
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reference {
    request: String,
}

pub(super) async fn start(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: Result<Query<Reference>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(reference) = query.map_err(|_| invalid())?;
    if !opaque(&reference.request) || headers.contains_key(header::AUTHORIZATION) {
        return Err(invalid());
    }
    let mut memory = state.direct()?.memory()?;
    let request = memory
        .requests
        .remove(&reference.request)
        .ok_or(ApiError::new(ErrorCode::UnavailableResource))?;
    let mut response = StatusCode::SEE_OTHER.into_response();
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/account"));
    memory.bind(&headers, Some(request), &mut response)?;
    Ok(response)
}

pub(super) async fn decision(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<Decision>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(&headers, true)?;
    let identity = slot.identity()?;
    let Json(body) = body.map_err(json_error)?;
    let mut flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let request = flow
        .handoff
        .clone()
        .filter(|r| r.expires > Instant::now())
        .ok_or_else(forbidden)?;
    let proof = flow.proof.as_ref().ok_or_else(forbidden)?;
    let retained = proof.reservation.is_none();
    let hosted = state.hosted()?;
    let subject = identity.principal().subject();
    let mut callback =
        Url::parse(&direct.clients[&request.client].redirect_uri).map_err(|_| invalid())?;
    let grant = match (body.approve, request.scope.as_str(), body.grant) {
        (true, WRITER, Some(grant)) if !grant.group_refs.is_empty() && retained => {
            owner::check_selection(&state, &slot, &proof.generation, &request.client, &grant)
                .await?;
            Some(grant)
        }
        (false, _, None) => None,
        (true, "identity", None) if !request.persistent || retained => None,
        _ => return Err(invalid()),
    };
    let _transition = hosted.transition.lock().await;
    slot.check()?;
    if request.expires <= Instant::now() {
        return Err(unauthenticated());
    }
    if body.approve {
        if retained {
            owner::current(hosted, &slot, &proof.generation).await?;
        }
        let value = random_value()?;
        if direct.memory()?.codes.len() >= 512 {
            return Err(limited());
        }
        let grant = if let Some(grant) = grant {
            Some(
                hosted
                    .store
                    .replace_group_send_grant(&proof.generation, &request.client, grant)
                    .await?,
            )
        } else {
            None
        };
        direct.memory()?.codes.insert(
            digest(&value),
            Code {
                expires: Instant::now() + Duration::from_secs(60),
                client: request.client,
                challenge: request.challenge,
                subject: subject.to_owned(),
                generation: proof.generation.id().to_owned(),
                retained,
                persistent: request.persistent,
                grant,
            },
        );
        callback.query_pairs_mut().append_pair("code", &value);
    } else {
        callback
            .query_pairs_mut()
            .append_pair("error", "access_denied");
    }
    flow.handoff = None;
    if !retained {
        // Drop the logout reservation, including on identity-only approval.
        flow.proof = None;
        slot.cancel.cancel();
    }
    callback
        .query_pairs_mut()
        .append_pair("state", &request.state);
    Ok(Json(json!({"redirect_uri":callback})))
}

pub(super) async fn exchange(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Form<Exchange>, FormRejection>,
) -> Result<Response, ApiError> {
    let direct = state.direct()?;
    let client = direct.authenticate(&headers)?;
    let Form(request) = body.map_err(|_| invalid())?;
    let hosted = state.hosted()?;
    match (
        request.grant_type.as_str(),
        request.code,
        request.code_verifier,
        request.redirect_uri,
        request.refresh_token,
        request.telegram_user_id,
        request.session_binding,
    ) {
        ("session_status", None, None, None, None, Some(user), Some(binding))
            if positive_channel_id(&user).is_some() && opaque(&binding) =>
        {
            let active =
                tokens::session_status(hosted, &client, &user, &binding, owner::live_owner).await?;
            Ok(Json(json!({"active":active})).into_response())
        }
        ("refresh_token", None, None, None, Some(refresh), None, None) if opaque(&refresh) => {
            Ok(Json(tokens::refresh(hosted, &client, &refresh).await?).into_response())
        }
        ("authorization_code", Some(value), Some(verifier), Some(uri), None, None, None) => {
            if !opaque(&value)
                || uri != direct.clients[&client].redirect_uri
                || !(43..=128).contains(&verifier.len())
                || !verifier
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
            {
                return Err(invalid());
            }
            let challenge = URL_SAFE_NO_PAD.encode(digest(&verifier));
            let _transition = hosted.transition.lock().await;
            let code = {
                let mut memory = direct.memory()?;
                let key = digest(&value);
                let entry = memory.codes.get(&key).ok_or_else(unauthenticated)?;
                if entry.client != client || !same_token(&entry.challenge, &challenge) {
                    return Err(unauthenticated());
                }
                memory.codes.remove(&key).ok_or_else(unauthenticated)?
            };
            if code.retained
                && hosted
                    .store
                    .active(crate::identity::DIRECT_ISSUER, &code.subject)
                    .await?
                    .is_none_or(|g| g.id() != code.generation)
            {
                return Err(conflict());
            }
            if let Some(grant) = code.grant {
                Ok(
                    Json(tokens::issue(hosted, &client, &code.subject, &grant).await?)
                        .into_response(),
                )
            } else {
                let mut identity = json!({"telegram_user_id":code.subject,"scope":"identity","group_refs":[],"sending_enabled":false});
                if code.persistent {
                    identity["session_binding"] =
                        json!(tokens::bind_session(hosted, &client, &code.generation).await?);
                }
                Ok(Json(identity).into_response())
            }
        }
        _ => Err(invalid()),
    }
}

pub(super) async fn revoke(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Form<Revoke>, FormRejection>,
) -> Result<StatusCode, ApiError> {
    let client = state.direct()?.authenticate(&headers)?;
    let Form(body) = body.map_err(|_| invalid())?;
    if !opaque(&body.token) {
        return Err(invalid());
    }
    tokens::revoke(state.hosted()?, &client, &body.token).await?;
    Ok(StatusCode::NO_CONTENT)
}
