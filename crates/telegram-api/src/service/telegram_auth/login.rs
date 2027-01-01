//! A browser owns one in-flight challenge. The durable login reservation is moved out
//! during every Telegram operation so dropping a timed-out future schedules retirement.

use super::browser::{Flow, Proof, Slot};
use super::{ApiError, Direct, ServiceState, conflict, forbidden, invalid, unauthenticated};
use crate::contracts::ErrorCode;
use crate::service::http_error::from_telegram;
use crate::service::linking::{LoginReservation, session_config};
use crate::service::{AccountGeneration, json_error};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use qrcodegen::{QrCode, QrCodeEcc};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use telegram_core::config::{RateLimitConfig, TelegramConfig};
use telegram_core::telegram::client::{DirectLogin, LoginStep};
use tokio::time::Instant;

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Start {
    Qr {},
    Phone { phone: SecretString },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Code {
    code: SecretString,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Password {
    password: SecretString,
}

pub(super) enum Action {
    Start(Start),
    Inspect,
    Code(Code),
    Password(Password),
}

#[async_trait::async_trait]
pub(super) trait Session: Send {
    async fn advance(&mut self, action: &Action, hash: &str) -> Result<LoginStep, ApiError>;
    async fn finish(&mut self) -> Result<i64, ApiError>;
}

#[async_trait::async_trait]
impl Session for DirectLogin {
    async fn advance(&mut self, action: &Action, hash: &str) -> Result<LoginStep, ApiError> {
        match action {
            Action::Start(Start::Qr {}) => self.start_qr(hash).await,
            Action::Start(Start::Phone { phone }) => {
                self.start_phone(phone.expose_secret(), hash).await
            }
            Action::Inspect => self.poll_qr(hash).await,
            Action::Code(code) => self.code(code.code.expose_secret()).await,
            Action::Password(password) => self.password(password.password.expose_secret()).await,
        }
        .map_err(from_telegram)
    }

    async fn finish(&mut self) -> Result<i64, ApiError> {
        let result = self.account_id().await.map_err(from_telegram);
        self.close().await;
        result
    }
}

pub(super) type Open =
    fn(
        TelegramConfig,
        RateLimitConfig,
    ) -> futures::future::BoxFuture<'static, Result<Box<dyn Session>, ApiError>>;

pub(super) fn open(
    config: TelegramConfig,
    rates: RateLimitConfig,
) -> futures::future::BoxFuture<'static, Result<Box<dyn Session>, ApiError>> {
    Box::pin(async move {
        let login = DirectLogin::open(&config, &rates)
            .await
            .map_err(from_telegram)?;
        Ok(Box::new(login) as Box<dyn Session>)
    })
}

pub(super) struct Challenge {
    login: Box<dyn Session>,
    generation: AccountGeneration,
    reservation: LoginReservation,
    permit: tokio::sync::OwnedSemaphorePermit,
    step: Option<LoginStep>,
    last_poll: Option<Instant>,
}

fn qr(token: &[u8]) -> Result<Vec<String>, ApiError> {
    if token.is_empty() || token.len() > 256 {
        return Err(forbidden());
    }
    let link = format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token));
    let qr = QrCode::encode_text(&link, QrCodeEcc::Medium).map_err(|_| forbidden())?;
    Ok((0..qr.size())
        .map(|y| {
            (0..qr.size())
                .map(|x| if qr.get_module(x, y) { '1' } else { '0' })
                .collect()
        })
        .collect())
}

pub(super) fn view(direct: &Direct, slot: &Slot, flow: &Flow) -> Result<Json<Value>, ApiError> {
    slot.check()?;
    let mut data = json!({"step":"ready","csrf_token":slot.csrf});
    if let Some(request) = &flow.handoff {
        if request.expires <= Instant::now() {
            return Err(unauthenticated());
        }
        data["app"] = json!(direct.clients[&request.client].name);
        data["client_id"] = json!(request.client);
        data["scope"] = json!(request.scope);
        if request.persistent {
            data["persistent_session"] = json!(true);
        }
    }
    if let Some(proof) = &flow.proof {
        data["step"] = json!("verified");
        data["telegram_user_id"] = json!(slot.identity()?.principal().subject());
        data["retained"] = json!(proof.reservation.is_none());
        if proof.reservation.is_none() {
            data["generation"] = json!(proof.generation.id());
        }
    } else if let Some(step) = flow.challenge.as_ref().and_then(|c| c.step.as_ref()) {
        match step {
            LoginStep::Qr { token, expires } => {
                data["step"] = json!("qr");
                data["qr"] = json!(qr(token)?);
                data["expires_at"] = json!(expires);
            }
            LoginStep::Code => data["step"] = json!("code"),
            LoginStep::Password => data["step"] = json!("password"),
            LoginStep::Authorized => return Err(conflict()),
        }
    }
    Ok(Json(data))
}

async fn handle(
    state: &ServiceState,
    headers: &HeaderMap,
    action: Action,
) -> Result<Response, ApiError> {
    let direct = state.direct()?;
    let hosted = state.hosted()?;
    let slot = direct.slot(headers, !matches!(action, Action::Inspect))?;
    let mut flow = slot.flow.try_lock().map_err(|_| conflict())?;
    slot.check()?;
    let config = &hosted.config.telegram;
    let hash = config
        .api_hash
        .as_ref()
        .ok_or_else(forbidden)?
        .expose_secret();
    let operation = async {
        let mut challenge = match (
            &action,
            flow.challenge.as_ref().and_then(|c| c.step.as_ref()),
        ) {
            (Action::Start(_), None) if flow.proof.is_none() => {
                let permit = Arc::clone(&direct.pending)
                    .try_acquire_owned()
                    .map_err(|_| super::limited())?;
                direct.memory()?.start(headers, &flow)?;
                let generation = hosted.store.start_direct().await?;
                // Opening fresh local storage cannot authorize a session. Before either
                // first authentication RPC, switch from discard to durable remote logout.
                let mut opening = LoginReservation::new(&hosted.store, &generation);
                let login = (direct.open)(
                    session_config(config, &generation),
                    hosted.config.rate_limiting.clone(),
                )
                .await?;
                opening.disarm();
                let reservation = LoginReservation::verifying(&hosted.store, &generation).await?;
                Challenge {
                    login,
                    generation,
                    reservation,
                    permit,
                    step: None,
                    last_poll: None,
                }
            }
            (Action::Inspect, Some(LoginStep::Qr { .. })) => {
                if flow
                    .challenge
                    .as_ref()
                    .and_then(|c| c.last_poll)
                    .is_some_and(|last| last.elapsed().as_millis() < 500)
                {
                    return Err(super::limited());
                }
                flow.challenge.take().ok_or_else(conflict)?
            }
            (Action::Inspect, _) => return Ok(None),
            (Action::Code(_), Some(LoginStep::Code))
            | (Action::Password(_), Some(LoginStep::Password)) => {
                flow.challenge.take().ok_or_else(conflict)?
            }
            _ => return Err(conflict()),
        };
        let observe_wait = |error: &ApiError| {
            if let Some(wait) = error.retry_after()
                && let Ok(mut memory) = direct.memory()
            {
                memory.flood(headers, wait);
            }
        };
        let step = challenge
            .login
            .advance(&action, hash)
            .await
            .inspect_err(observe_wait)?;
        if matches!(step, LoginStep::Authorized) {
            let id = challenge.login.finish().await.inspect_err(observe_wait)?;
            if id <= 0
                || flow
                    .handoff
                    .as_ref()
                    .and_then(|r| r.expected)
                    .is_some_and(|expected| expected != id)
            {
                slot.cancel.cancel();
                return Err(forbidden());
            }
            let proof = Proof {
                generation: challenge.generation,
                reservation: Some((challenge.reservation, challenge.permit)),
                replace: None,
                expires: slot.expires,
            };
            Ok(Some((id, proof)))
        } else {
            challenge.step = Some(step);
            if matches!(action, Action::Inspect) {
                challenge.last_poll = Some(Instant::now());
            }
            flow.challenge = Some(challenge);
            Ok(None)
        }
    };
    let outcome = tokio::select! {
        biased;
        _=slot.cancel.cancelled()=>return Err(unauthenticated()),
        _=hosted.cancellation.cancelled()=>return Err(ApiError::new(ErrorCode::Unavailable)),
        _=tokio::time::sleep_until(slot.expires)=>return Err(unauthenticated()),
        result=operation=>result?,
    };
    if let Some((id, proof)) = outcome {
        let _transition = hosted.transition.lock().await;
        let (owner, cookies) = direct
            .memory()?
            .verify(headers, &slot, &mut flow, id, proof)?;
        let verified = owner.flow.try_lock().map_err(|_| conflict())?;
        Ok((cookies, view(direct, &owner, &verified)?).into_response())
    } else {
        Ok(view(direct, &slot, &flow)?.into_response())
    }
}

pub(super) async fn inspect(
    State(s): State<Arc<ServiceState>>,
    h: HeaderMap,
) -> Result<Response, ApiError> {
    handle(&s, &h, Action::Inspect).await
}
pub(super) async fn start(
    State(s): State<Arc<ServiceState>>,
    h: HeaderMap,
    body: Result<Json<Start>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(json_error)?;
    if let Start::Phone { phone } = &request {
        let number = phone.expose_secret();
        if !(4..=17).contains(&number.len())
            || !number.starts_with('+')
            || !number[1..].bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid());
        }
    }
    handle(&s, &h, Action::Start(request)).await
}
pub(super) async fn code(
    State(s): State<Arc<ServiceState>>,
    h: HeaderMap,
    body: Result<Json<Code>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(json_error)?;
    let code = request.code.expose_secret();
    if !(1..=64).contains(&code.len()) || code.chars().any(char::is_control) {
        return Err(invalid());
    }
    handle(&s, &h, Action::Code(request)).await
}
pub(super) async fn password(
    State(s): State<Arc<ServiceState>>,
    h: HeaderMap,
    body: Result<Json<Password>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body.map_err(json_error)?;
    if !(1..=1024).contains(&request.password.expose_secret().len()) {
        return Err(invalid());
    }
    handle(&s, &h, Action::Password(request)).await
}
