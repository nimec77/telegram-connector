//! Owner authority is bound to the exact retained generation, even across concurrent relinks.

use super::browser::Slot;
use super::transactions::WRITER;
use super::{ApiError, Hosted, ServiceState, conflict, forbidden, invalid, login, unauthenticated};
use crate::contracts::groups::GroupRef;
use crate::contracts::{
    ErrorCode, GroupSendGrant, ReplaceGroupSendGrant, Scope, SessionInfo, SessionKind,
};
use crate::identity::DIRECT_ISSUER;
use crate::service::accounts::{self, AccountInfo, ActiveAccount};
use crate::service::http_error::from_telegram;
use crate::service::registry::AccountLease;
use crate::service::{AccountGeneration, json_error, request_deadline};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use telegram_core::operations::OperationContext;
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::types::{ChatType, PeerNamespace};
use tokio::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Retain {
    replace: bool,
}

pub(super) async fn current(
    hosted: &Hosted,
    slot: &Slot,
    generation: &AccountGeneration,
) -> Result<(), ApiError> {
    if hosted
        .store
        .active(DIRECT_ISSUER, slot.identity()?.principal().subject())
        .await?
        .as_ref()
        != Some(generation)
    {
        return Err(conflict());
    }
    slot.check()
}

pub(super) async fn live_owner(
    hosted: &Hosted,
    subject: &str,
    generation: &AccountGeneration,
) -> Result<bool, ApiError> {
    let context = OperationContext::new(request_deadline(), hosted.cancellation.child_token());
    let lease = hosted
        .open_account(DIRECT_ISSUER, subject, generation, &context)
        .await?;
    lease.limiter().acquire(1).await.map_err(from_telegram)?;
    verify_admitted_owner(&lease, subject).await
}

/// The caller has charged this self lookup individually or as part of a batch.
pub(super) async fn verify_admitted_owner(
    lease: &AccountLease<ActiveAccount>,
    subject: &str,
) -> Result<bool, ApiError> {
    match lease.client().client.personal_account_id().await {
        Ok(id) => Ok(id.to_string() == subject),
        Err(telegram_core::error::Error::Auth(_)) => Ok(false),
        Err(error) => Err(from_telegram(error)),
    }
}

pub(super) async fn retain(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<Retain>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(request) = body.map_err(json_error)?;
    retain_checked(&state, &headers, request.replace, live_owner).await
}

pub(super) async fn retain_checked(
    state: &ServiceState,
    headers: &HeaderMap,
    replace: bool,
    verify: impl AsyncFnOnce(&Hosted, &str, &AccountGeneration) -> Result<bool, ApiError>,
) -> Result<Json<Value>, ApiError> {
    let direct = state.direct()?;
    let hosted = state.hosted()?;
    let slot = direct.slot(headers, true)?;
    let identity = slot.identity()?;
    let subject = identity.principal().subject();
    let mut flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let expected = flow.handoff.as_ref().and_then(|r| r.expected);
    let proof = flow.proof.as_mut().ok_or_else(forbidden)?;
    if proof.reservation.is_none() {
        return Err(conflict());
    }
    let active = hosted.store.active(DIRECT_ISSUER, subject).await?;
    if replace && (active.is_none() || active != proof.replace) {
        return Err(forbidden());
    }
    let valid = if let Some(previous) = &active {
        verify(hosted, subject, previous).await?
    } else {
        false
    };
    let _transition = hosted.transition.lock().await;
    slot.check()?;
    if proof.expires <= Instant::now() {
        return Err(unauthenticated());
    }
    if hosted.store.active(DIRECT_ISSUER, subject).await? != active {
        return Err(conflict());
    }
    if active.is_some() && !valid {
        if !replace {
            proof.replace = active;
            return Err(conflict());
        }
        let _retired = accounts::retire_owner(hosted, identity.principal()).await?;
        direct.memory()?.invalidate(subject, Some(&slot));
    } else if replace {
        return Err(conflict());
    }
    let verified = subject.parse().map_err(|_| forbidden())?;
    let generation = hosted
        .store
        .activate_direct(&proof.generation, verified, expected)
        .await?;
    if generation != proof.generation && (!valid || Some(generation.clone()) != active) {
        return Err(conflict());
    }
    if let Some((mut reservation, _permit)) = proof.reservation.take() {
        reservation.disarm();
    }
    proof.generation = generation;
    proof.replace = None;
    login::view(direct, &slot, &flow)
}

pub(super) async fn session(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<SessionInfo>, ApiError> {
    let slot = state.direct()?.slot(&headers, false)?;
    let identity = slot.identity()?;
    Ok(Json(SessionInfo {
        client_id: super::OWNER.into(),
        scopes: vec![Scope::Link],
        expires_at_unix: identity.expires_at(),
        kind: SessionKind::BrowserOwner,
        csrf_token: Some(slot.csrf.clone()),
    }))
}

pub(super) async fn account(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(&headers, false)?;
    let flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let generation = flow.retained()?;
    let hosted = state.hosted()?;
    let _transition = hosted.transition.lock().await;
    current(hosted, &slot, generation).await?;
    let status = hosted
        .store
        .status(DIRECT_ISSUER, slot.identity()?.principal().subject())
        .await?;
    let mut clients = Vec::new();
    for (id, entry) in &direct.clients {
        clients.push(json!({"id":id,"name":entry.name,"group_refs":[]}));
    }
    Ok(Json(
        json!({"state":status,"generation":generation.id(),"cached_status":null,"group_send_clients":clients}),
    ))
}

pub(super) async fn unlink(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<AccountInfo>, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(&headers, true)?;
    let flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let generation = flow.retained()?;
    let hosted = state.hosted()?;
    let _transition = hosted.transition.lock().await;
    current(hosted, &slot, generation).await?;
    let principal = slot.identity()?.principal();
    let result = accounts::retire_owner(hosted, principal).await?;
    direct.memory()?.invalidate(principal.subject(), None);
    Ok(result)
}

pub(super) async fn grant(
    State(state): State<Arc<ServiceState>>,
    Path(client): Path<String>,
    headers: HeaderMap,
) -> Result<Json<GroupSendGrant>, ApiError> {
    let slot = state.direct()?.picker_slot(&headers)?;
    let hosted = state.hosted()?;
    if !hosted.config.group_text_clients.contains_key(&client) {
        return Err(ApiError::new(ErrorCode::UnavailableResource));
    }
    let flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let generation = flow.retained()?;
    let _transition = hosted.transition.lock().await;
    current(hosted, &slot, generation).await?;
    Ok(Json(
        hosted
            .store
            .load_group_send_grant(generation, &client)
            .await?
            .0,
    ))
}

pub(super) async fn remove(
    State(state): State<Arc<ServiceState>>,
    Path(client): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ReplaceGroupSendGrant>, JsonRejection>,
) -> Result<Json<GroupSendGrant>, ApiError> {
    let slot = state.direct()?.slot(&headers, true)?;
    let Json(update) = body.map_err(json_error)?;
    let hosted = state.hosted()?;
    if !hosted.config.group_text_clients.contains_key(&client) {
        return Err(ApiError::new(ErrorCode::UnavailableResource));
    }
    let flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let generation = flow.retained()?;
    let _transition = hosted.transition.lock().await;
    current(hosted, &slot, generation).await?;
    let (old, _) = hosted
        .store
        .load_group_send_grant(generation, &client)
        .await?;
    if update
        .group_refs
        .iter()
        .any(|g| !old.group_refs.contains(g))
    {
        return Err(forbidden());
    }
    Ok(Json(
        hosted
            .store
            .replace_group_send_grant(generation, &client, update)
            .await?,
    ))
}

type Directory = BTreeMap<String, String>;

async fn joined(
    state: &ServiceState,
    slot: &Slot,
    generation: &AccountGeneration,
    client: &str,
) -> Result<Directory, ApiError> {
    let hosted = state.hosted()?;
    if !hosted.config.writer_enabled(client) {
        return Err(forbidden());
    }
    #[cfg(test)]
    if let Some(groups) = &state.direct()?.groups {
        return Ok(groups.clone());
    }
    let opening = OperationContext::new(request_deadline(), hosted.cancellation.child_token());
    let lease = hosted.lease(slot.identity()?, generation, &opening).await?;
    let context = OperationContext::new(request_deadline(), lease.cancellation().child_token());
    let mut offset = 0;
    let mut joined = Directory::new();
    loop {
        let page = lease
            .client()
            .operations
            .list_groups(100, offset, &context)
            .await
            .map_err(from_telegram)?;
        for group in &page.channels {
            if group.peer_namespace == Some(PeerNamespace::Channel)
                && group.chat_type == ChatType::Supergroup
            {
                let reference = GroupRef::Supergroup(group.id.get()).to_string();
                if hosted.config.group_send_allowed(client, &reference) {
                    joined.insert(reference, group.name.to_string());
                }
            }
        }
        offset = offset.saturating_add(page.channels.len() as u32);
        if page.channels.is_empty()
            || offset as usize >= page.total
            || joined.len() == hosted.config.group_text_clients[client].len()
        {
            return Ok(joined);
        }
    }
}

pub(super) async fn groups(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let slot = state.direct()?.picker_slot(&headers)?;
    let flow = slot.flow.try_lock().map_err(|_| conflict())?;
    let generation = flow.retained()?;
    let request = flow
        .handoff
        .as_ref()
        .filter(|r| r.scope == WRITER)
        .ok_or_else(forbidden)?;
    let groups = joined(&state, &slot, generation, &request.client).await?;
    if request.expires <= Instant::now() {
        return Err(unauthenticated());
    }
    current(state.hosted()?, &slot, generation).await?;
    Ok(Json(
        json!({"groups":groups.into_iter().map(|(group_ref,name)|json!({"group_ref":group_ref,"name":name})).collect::<Vec<_>>()}),
    ))
}

pub(super) async fn check_selection(
    state: &ServiceState,
    slot: &Slot,
    generation: &AccountGeneration,
    client: &str,
    update: &ReplaceGroupSendGrant,
) -> Result<(), ApiError> {
    let hosted = state.hosted()?;
    if update.group_refs.len() > 20
        || update
            .group_refs
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != update.group_refs.len()
    {
        return Err(invalid());
    }
    if update
        .group_refs
        .iter()
        .any(|group| !hosted.config.group_send_allowed(client, group))
    {
        return Err(forbidden());
    }
    let (previous, _) = hosted
        .store
        .load_group_send_grant(generation, client)
        .await?;
    if update.generation != generation.id() || update.expected_revision != previous.revision {
        return Err(conflict());
    }
    let names = joined(state, slot, generation, client).await?;
    if update
        .group_refs
        .iter()
        .any(|group| !names.contains_key(group))
    {
        return Err(forbidden());
    }
    Ok(())
}
