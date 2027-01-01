//! Read-only advice for a confidential backend before starting writer consent.

use super::{ApiError, Hosted, ServiceState, forbidden, invalid, owner, tokens, transactions};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::contracts::telegram_auth::{EligibilityRequest, EligibilityStatus, WriterEligibility};
use crate::identity::DIRECT_ISSUER;
use crate::service::accounts::{ActiveAccount, positive_channel_id};
use crate::service::group_discovery::ProbeTokens;
use crate::service::http_error::from_telegram;
use crate::service::registry::AccountLease;
use crate::service::{AccountGeneration, json_error, request_deadline};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::HeaderMap;
use std::sync::Arc;
use telegram_core::error::Error;
use telegram_core::operations::OperationContext;
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::GroupMembership;

fn connection_required() -> WriterEligibility {
    WriterEligibility {
        status: EligibilityStatus::ConnectionRequired,
        group_refs: Vec::new(),
        complete: false,
    }
}

fn candidates<'a>(hosted: &'a Hosted, client: &str) -> Result<Vec<(&'a str, i64)>, ApiError> {
    let config = &hosted.config;
    if !config.registered_clients.contains(client) || !config.writer_enabled(client) {
        return Err(forbidden());
    }
    let mut groups = Vec::new();
    for name in &config.group_text_clients[client] {
        if config.group_send_allowed(client, name) {
            let Ok(GroupRef::Supergroup(id)) = name.parse() else {
                return Err(ApiError::new(ErrorCode::Unavailable));
            };
            groups.push((name.as_str(), id));
        }
    }
    groups.sort_unstable();
    Ok(groups)
}

pub(super) async fn check(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<EligibilityRequest>, JsonRejection>,
) -> Result<Json<WriterEligibility>, ApiError> {
    let client = state.direct()?.authenticate(&headers)?;
    let Json(request) = body.map_err(json_error)?;
    let subject = &request.telegram_user_id;
    positive_channel_id(subject).ok_or_else(invalid)?;
    let hosted = state.hosted()?;
    let groups = candidates(hosted, &client)?;
    let Some(binding) = request.session_binding.as_deref() else {
        return Ok(Json(connection_required()));
    };
    if !transactions::opaque(binding) {
        return Err(invalid());
    }
    let Some(generation) = tokens::bound_generation(hosted, &client, subject, binding).await?
    else {
        return Ok(Json(connection_required()));
    };

    // Neither SQLite nor the transition guard spans a Telegram call. Even a
    // cancelled account opening may mean a concurrent unlink or replacement.
    let result = inspect(hosted, subject, &generation, &groups).await;
    let _transition = hosted.transition.lock().await;
    if candidates(hosted, &client)? != groups {
        return Err(forbidden());
    }
    if tokens::bound_generation(hosted, &client, subject, binding)
        .await?
        .as_ref()
        != Some(&generation)
    {
        return Ok(Json(connection_required()));
    }
    result.map(Json)
}

async fn inspect(
    hosted: &Hosted,
    subject: &str,
    generation: &AccountGeneration,
    groups: &[(&str, i64)],
) -> Result<WriterEligibility, ApiError> {
    let context = OperationContext::new(request_deadline(), hosted.cancellation.child_token());
    let lease = hosted
        .open_account(DIRECT_ISSUER, subject, generation, &context)
        .await?;
    tokio::select! {
        biased;
        _ = hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        _ = lease.cancellation().cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        _ = tokio::time::sleep_until(context.deadline()) => Err(ApiError::new(ErrorCode::Timeout)),
        result = probe(&lease, subject, groups) => result,
    }
}

enum Probe<'a> {
    Owner,
    Membership(&'a str, i64),
}

async fn probe(
    lease: &AccountLease<ActiveAccount>,
    subject: &str,
    groups: &[(&str, i64)],
) -> Result<WriterEligibility, ApiError> {
    let mut checks = Vec::with_capacity(groups.len() + 2);
    checks.push(Probe::Owner);
    checks.extend(groups.iter().map(|&(name, id)| Probe::Membership(name, id)));
    checks.push(Probe::Owner);
    let mut group_refs = Vec::new();
    let mut complete = true;
    // Admit a full batch before spending the first token. Otherwise a client
    // honoring Retry-After could exhaust each refill on the same first probe.
    let capacity = lease.limiter().capacity() as usize;
    for (index, batch) in checks.chunks(capacity).enumerate() {
        let mut tokens = ProbeTokens::reserve(
            lease.limiter(),
            batch.len() as u32,
            index != 0,
            request_deadline(),
        )
        .await?;
        for check in batch {
            tokens.consume();
            let Probe::Membership(name, id) = *check else {
                if !owner::verify_admitted_owner(lease, subject).await? {
                    return Ok(connection_required());
                }
                continue;
            };
            match lease
                .client()
                .client
                .targeted_supergroup_membership(id)
                .await
            {
                Ok(GroupMembership::Joined { .. }) => group_refs.push(name.to_owned()),
                Ok(GroupMembership::NotJoined) => {}
                Ok(GroupMembership::Inconclusive) => complete = false,
                Err(Error::Auth(_)) => return Ok(connection_required()),
                Err(error) => return Err(from_telegram(error)),
            }
        }
    }
    let status = match (group_refs.is_empty(), complete) {
        (false, _) => EligibilityStatus::Eligible,
        (true, true) => EligibilityStatus::None,
        (true, false) => EligibilityStatus::Unknown,
    };
    Ok(WriterEligibility {
        status,
        group_refs,
        complete,
    })
}
