//! Private join intents and one-use owner consent. The status endpoint never submits a join.

mod execution;

use super::browser::{Slot, WINDOW};
use super::join_ledger::{self as ledger, Spec};
use super::{
    ApiError, Backend, Direct, ServiceState, conflict, forbidden, invalid, limited, tokens,
    transactions,
};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::contracts::telegram_auth::{
    JoinDecision, JoinIntentRequest, JoinReview, JoinStatusRequest,
};
use crate::identity::{DIRECT_ISSUER, unix_now};
use crate::service::accounts::positive_channel_id;
use crate::service::browser_auth::random_value;
use crate::service::{AccountGeneration, group_send_store, json_error, request_deadline};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::sync::{Arc, Weak};
use subtle::ConstantTimeEq as _;
use telegram_core::operations::CancellationToken;
use tokio::time::Instant;
use url::Url;

#[derive(Clone)]
struct Intent {
    spec: Spec,
    state: String,
    expires: Instant,
    expires_at: u64,
}

#[derive(Clone)]
pub(super) struct Ticket {
    intent: Arc<Intent>,
    review: Option<(Weak<Slot>, Vec<Selection>)>,
}

impl Ticket {
    pub(super) fn expires(&self) -> Instant {
        self.intent.expires
    }
    pub(super) fn subject(&self) -> &str {
        &self.intent.spec.subject
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Join,
    RequestApproval,
    AlreadyMember,
    Unavailable,
}

#[derive(Clone, Serialize)]
struct Selection {
    group_ref: String,
    username: String,
    title: String,
    action: Action,
}

impl Selection {
    fn actionable(&self) -> bool {
        matches!(self.action, Action::Join | Action::RequestApproval)
    }
}

fn unavailable() -> ApiError {
    ApiError::new(ErrorCode::Unavailable)
}
fn digest(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn policy(state: &ServiceState, client: &str) -> Result<Vec<u8>, ApiError> {
    let direct = state.direct()?;
    let backend = direct.clients.get(client).ok_or_else(forbidden)?;
    let config = &state.hosted()?.config;
    if backend.join_groups.is_empty()
        || !config.registered_clients.contains(client)
        || !config.writer_enabled(client)
    {
        return Err(forbidden());
    }
    let mut pins = Vec::new();
    for name in &backend.join_groups {
        if !config.group_send_allowed(client, name) {
            return Err(forbidden());
        }
        pins.push((
            name,
            backend.group_usernames.get(name).ok_or_else(forbidden)?,
        ));
    }
    let scope = (&direct.origin, &backend.name, &backend.redirect_uri, pins);
    Ok(digest(serde_json::to_vec(&scope).map_err(|_| unavailable())?).to_vec())
}

fn validate_groups(backend: &Backend, groups: &[String]) -> Result<(), ApiError> {
    if !(1..=20).contains(&groups.len())
        || groups.windows(2).any(|p| p[0] >= p[1])
        || groups
            .iter()
            .any(|name| !matches!(name.parse(), Ok(GroupRef::Supergroup(_))))
    {
        return Err(invalid());
    }
    if groups
        .iter()
        .any(|name| !backend.join_groups.contains(name))
    {
        return Err(forbidden());
    }
    Ok(())
}

// The caller holds the transition guard. Always compare with the actual active
// connection. The ledger and the browser ticket retain only a binding digest.
async fn current(state: &ServiceState, spec: &Spec) -> Result<AccountGeneration, ApiError> {
    let hosted = state.hosted()?;
    if hosted.cancellation.is_cancelled() {
        return Err(unavailable());
    }
    if policy(state, &spec.client)? != spec.policy {
        return Err(forbidden());
    }
    let generation = hosted
        .store
        .active(DIRECT_ISSUER, &spec.subject)
        .await?
        .filter(|g| g.id() == spec.generation)
        .ok_or_else(forbidden)?;
    let binding = tokens::login_binding(hosted, &spec.client, &spec.generation)
        .await?
        .ok_or_else(forbidden)?;
    if !bool::from(digest(binding).as_slice().ct_eq(&spec.binding)) {
        return Err(forbidden());
    }
    Ok(generation)
}

async fn scope(
    state: &ServiceState,
    client: String,
    subject: String,
    binding: &str,
    operation_id: String,
) -> Result<Spec, ApiError> {
    if !group_send_store::valid_operation_id(&operation_id)
        || positive_channel_id(&subject).is_none()
        || !transactions::opaque(binding)
    {
        return Err(invalid());
    }
    let policy = policy(state, &client)?;
    let generation = tokens::bound_generation(state.hosted()?, &client, &subject, binding)
        .await?
        .ok_or_else(forbidden)?;
    Ok(Spec {
        client,
        subject,
        operation_id,
        generation: generation.id().to_owned(),
        binding: digest(binding).to_vec(),
        policy,
        fingerprint: vec![],
        groups: vec![],
    })
}

pub(super) async fn create(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<JoinIntentRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let direct = state.direct()?;
    let client = direct.authenticate(&headers)?;
    let Json(mut req) = body.map_err(json_error)?;
    let backend = &direct.clients[&client];
    if req.redirect_uri != backend.redirect_uri || !transactions::opaque(&req.state) {
        return Err(invalid());
    }
    req.group_refs.sort_unstable();
    validate_groups(backend, &req.group_refs)?;
    let hosted = state.hosted()?;
    let _guard = hosted.transition.lock().await;
    let mut spec = scope(
        &state,
        client,
        req.telegram_user_id,
        &req.session_binding,
        req.operation_id,
    )
    .await?;
    spec.groups = req.group_refs;
    spec.fingerprint =
        digest(serde_json::to_vec(&(&spec, &req.state)).map_err(|_| unavailable())?).to_vec();
    let expires = Instant::now() + WINDOW;
    let reference = random_value()?;
    let key = digest(format!("{}:{}", spec.client, req.state));
    {
        let mut memory = direct.memory()?;
        if memory.joins.len() >= 512 || memory.states.len() >= 2048 {
            return Err(limited());
        }
        if memory.states.contains_key(&key) {
            return Err(conflict());
        }
        memory.charge(format!("join:{}", spec.client), 128)?;
    }
    ledger::cooldown(hosted, &spec.subject).await?;
    let snapshot = ledger::create(hosted, &spec).await?;
    let intent = Arc::new(Intent {
        spec,
        state: req.state,
        expires,
        expires_at: snapshot.expires_at,
    });
    let mut memory = direct.memory()?;
    if memory.states.contains_key(&key) {
        return Err(conflict());
    }
    memory.states.insert(key, expires);
    memory.joins.insert(
        digest(&reference),
        Ticket {
            intent,
            review: None,
        },
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "authorization_url":format!("{}/account/join#{reference}",direct.origin),
            "expires_at":snapshot.expires_at
        })),
    ))
}

impl Intent {
    fn check(&self, slot: &Slot) -> Result<(), ApiError> {
        slot.check()?;
        if Instant::now() >= self.expires || unix_now()? >= self.expires_at {
            return Err(conflict());
        }
        if slot.identity()?.principal().subject() != self.spec.subject {
            return Err(forbidden());
        }
        let flow = slot.flow.try_lock().map_err(|_| conflict())?;
        if flow.retained()?.id() != self.spec.generation || flow.handoff.is_some() {
            return Err(forbidden());
        }
        Ok(())
    }

    async fn authorize(
        &self,
        state: &ServiceState,
        slot: &Slot,
    ) -> Result<AccountGeneration, ApiError> {
        self.check(slot)?;
        let generation = current(state, &self.spec).await?;
        self.check(slot)?;
        Ok(generation)
    }
}

fn ticket(
    direct: &Direct,
    slot: &Arc<Slot>,
    key: &str,
    decision: bool,
) -> Result<Ticket, ApiError> {
    if !transactions::opaque(key) {
        return Err(invalid());
    }
    let ticket = direct
        .memory()?
        .joins
        .get(&digest(key))
        .cloned()
        .ok_or_else(conflict)?;
    match &ticket.review {
        None if !decision => {}
        Some((owner, _)) if decision && owner.ptr_eq(&Arc::downgrade(slot)) => {}
        _ => return Err(forbidden()),
    }
    ticket.intent.check(slot)?;
    Ok(ticket)
}

pub(super) async fn review(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<JoinReview>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(&headers, true)?;
    let Json(req) = body.map_err(json_error)?;
    let hosted = state.hosted()?;
    let (intent, generation) = {
        let _guard = hosted.transition.lock().await;
        let intent = ticket(direct, &slot, &req.intent, false)?.intent;
        let generation = intent.authorize(&state, &slot).await?;
        if ledger::load(hosted, &intent.spec).await?.state != ledger::State::Awaiting {
            return Err(conflict());
        }
        ledger::cooldown(hosted, &intent.spec.subject).await?;
        direct
            .memory()?
            .joins
            .remove(&digest(&req.intent))
            .ok_or_else(conflict)?;
        (intent, generation)
    };
    let result = execution::preview(&state, &slot, &intent, &generation).await;
    let _guard = hosted.transition.lock().await;
    intent.authorize(&state, &slot).await?;
    if ledger::load(hosted, &intent.spec).await?.state != ledger::State::Awaiting {
        return Err(conflict());
    }
    intent.check(&slot)?;
    let groups = match result {
        Ok(groups) => groups,
        Err(error) => {
            // The review was rate-limited before any confirmation was issued.
            // Retain the original lifetime and require the same checks on retry.
            if error.0 == ErrorCode::RateLimited {
                direct.memory()?.joins.insert(
                    digest(req.intent),
                    Ticket {
                        intent,
                        review: None,
                    },
                );
            }
            return Err(error);
        }
    };
    let confirmation = random_value()?;
    let result = json!({"app":direct.clients[&intent.spec.client].name,"client_id":intent.spec.client,
        "telegram_user_id":intent.spec.subject,"confirmation":confirmation,"expires_at":intent.expires_at,"groups":groups});
    direct.memory()?.joins.insert(
        digest(confirmation),
        Ticket {
            intent,
            review: Some((Arc::downgrade(&slot), groups)),
        },
    );
    Ok(Json(result))
}

pub(super) async fn decide(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<JoinDecision>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(&headers, true)?;
    let Json(req) = body.map_err(json_error)?;
    let hosted = state.hosted()?;
    let deadline = request_deadline();
    let guard = hosted.transition.lock().await;
    let ticket = ticket(direct, &slot, &req.confirmation, true)?;
    let intent = ticket.intent;
    let (_, groups) = ticket.review.ok_or_else(conflict)?;
    let generation = intent.authorize(&state, &slot).await?;
    let permit = if req.approve {
        if !groups.iter().any(Selection::actionable) {
            return Err(invalid());
        }
        ledger::cooldown(hosted, &intent.spec.subject).await?;
        Some(
            Arc::clone(&hosted.group_workers)
                .try_acquire_owned()
                .map_err(|_| limited())?,
        )
    } else {
        None
    };
    let mut callback =
        Url::parse(&direct.clients[&intent.spec.client].redirect_uri).map_err(|_| unavailable())?;
    callback
        .query_pairs_mut()
        .append_pair("state", &intent.state)
        .append_pair("operation_id", &intent.spec.operation_id);
    if !req.approve {
        callback
            .query_pairs_mut()
            .append_pair("error", "access_denied");
    }
    intent.check(&slot)?;
    direct
        .memory()?
        .joins
        .remove(&digest(req.confirmation))
        .ok_or_else(conflict)?;
    ledger::decide(hosted, &intent.spec, req.approve).await?;
    drop(guard);
    if let Some(permit) = permit {
        let abandoned = CancellationToken::new();
        let _disconnect = abandoned.clone().drop_guard();
        let worker = execution::run(
            Arc::clone(&state),
            Arc::clone(&slot),
            Arc::clone(&intent),
            generation,
            groups,
            deadline,
            abandoned,
        );
        tokio::spawn(async move {
            let _permit = permit;
            worker.await
        })
        .await
        .map_err(|_| unavailable())??;
        let _guard = hosted.transition.lock().await;
        intent.authorize(&state, &slot).await?;
    }
    Ok(Json(json!({"redirect_uri":callback})))
}

pub(super) async fn status(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<JoinStatusRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let client = state.direct()?.authenticate(&headers)?;
    let Json(req) = body.map_err(json_error)?;
    let hosted = state.hosted()?;
    let (spec, snapshot) = {
        let _guard = hosted.transition.lock().await;
        let spec = scope(
            &state,
            client,
            req.telegram_user_id,
            &req.session_binding,
            req.operation_id,
        )
        .await?;
        let snapshot = ledger::load(hosted, &spec).await?;
        (spec, snapshot)
    };
    execution::status(&state, &spec, snapshot).await.map(Json)
}

#[cfg(test)]
impl Ticket {
    // Simulate a changed public target between review and the fresh Telegram read.
    pub(super) fn change_review(&mut self, mode: bool) {
        let (_, rows) = self.review.as_mut().expect("reviewed intent");
        if mode {
            rows[0].action = Action::RequestApproval;
        } else {
            rows[0].title = "Different".into();
        }
    }
}
