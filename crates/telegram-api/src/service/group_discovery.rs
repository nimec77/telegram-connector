//! Complete, caller-scoped snapshots of readable recording periods.

use super::accounts::ActiveAccount;
use super::authorization::ReadAccess;
use super::group_changes::{allows_group, cursor_binding};
use super::group_journal::ReplayStart;
use super::http_error::from_telegram;
use super::registry::AccountLease;
use super::{ApiError, ServiceState};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse as _, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grammers_client::session::types::PeerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use std::time::Duration;
use telegram_core::error::Error;
use telegram_core::rate_limiter::{RateLimiter, RateLimiterTrait as _};
use telegram_core::telegram::client::GroupMembership;
use tokio::time::{Instant, sleep_until};

#[derive(Serialize)]
struct Recording {
    group_ref: String,
    recording_period_id: String,
    replay_start: ReplayStart,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Serialize)]
struct Snapshot {
    groups: Vec<Recording>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Include {
    Title,
}

#[derive(Deserialize)]
pub(super) struct Parameters {
    include: Option<Include>,
}

pub(super) async fn list(
    State(state): State<Arc<ServiceState>>,
    query: Result<Query<Parameters>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let access = ReadAccess::direct_read(&state, &headers).await?;
    let Query(parameters) = query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    tokio::select! {
        biased;
        _ = sleep_until(access.credential_deadline()) => Err(ApiError::new(ErrorCode::Unauthenticated)),
        _ = sleep_until(access.opening_context().deadline()) => Err(ApiError::new(ErrorCode::Timeout)),
        _ = access.hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        result = snapshot(&access, parameters.include) => result,
    }
}

async fn snapshot(access: &ReadAccess, include: Option<Include>) -> Result<Response, ApiError> {
    let hosted = &access.hosted;
    let mut grants = hosted.grant_changes.subscribe();
    let mut selections = hosted.groups.consent_changes.subscribe();
    let initial = access.current().await.map_err(stale_snapshot)?;
    let settings = hosted.store.recordings(&access.generation).await?;
    let revision = settings.revision;
    let mut candidates = Vec::new();
    for (name, start) in settings.groups {
        let group = name
            .parse()
            .map_err(|()| ApiError::new(ErrorCode::Unavailable))?;
        if allows_group(access, group, &name) {
            candidates.push((group, name, start.epoch));
        }
    }

    if candidates.is_empty() {
        return Ok(Json(Snapshot { groups: Vec::new() }).into_response());
    }
    let lease = hosted.recording_lease(&access.generation)?;
    drop(initial);

    // A change notification may concern another account. Check this caller's
    // persisted revisions under the same lock used by owner saves and unlink.
    let current = async || {
        let transition = access.current().await.map_err(stale_snapshot)?;
        if hosted.store.recordings(&access.generation).await?.revision != revision {
            return Err(ApiError::new(ErrorCode::Unavailable));
        }
        Ok(transition)
    };
    let invalidated = async {
        loop {
            tokio::select! {
                _ = grants.recv() => (),
                result = selections.changed() => result.map_err(|_| ApiError::new(ErrorCode::Unavailable))?,
            }
            drop(current().await?);
        }
    };
    let collect = async {
        let capture = &lease.client().capture;
        let losses = match capture {
            Some(capture) => Some(capture.membership_losses().await),
            None => None,
        };
        let groups = readable_groups(access, &lease, &candidates, include).await?;
        let _transition = current().await?;
        if let (Some(capture), Some(before)) = (capture, losses)
            && capture.membership_losses().await != before
        {
            return Err(ApiError::new(ErrorCode::Unavailable));
        }
        Ok(Json(Snapshot { groups }).into_response())
    };
    tokio::select! {
        biased;
        _ = lease.cancellation().cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        result = invalidated => result,
        result = collect => result,
    }
}

async fn readable_groups(
    access: &ReadAccess,
    lease: &AccountLease<ActiveAccount>,
    candidates: &[(GroupRef, String, u64)],
    include: Option<Include>,
) -> Result<Vec<Recording>, ApiError> {
    let binding = cursor_binding(access)?;
    let generation = access.generation.id();
    let journal = access.hosted.groups.journal()?;
    let deadline = access.opening_context().deadline();
    let capacity = access.hosted.config.rate_limiting.max_tokens as usize;
    let mut groups = Vec::with_capacity(candidates.len());
    for (index, batch) in candidates.chunks(capacity).enumerate() {
        let mut tokens =
            ProbeTokens::reserve(lease.limiter(), batch.len() as u32, index != 0, deadline).await?;
        for (group, name, epoch) in batch {
            tokens.consume();
            let Some(title) = joined_title(lease, *group).await? else {
                continue;
            };
            let title = title.trim();
            let title = match include {
                Some(Include::Title) if !title.is_empty() => {
                    Some(title.chars().take(256).collect())
                }
                _ => None,
            };
            let replay_start = journal
                .replay_start(generation, &binding, name, *epoch)
                .await
                .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
            let period = format!("recording-period-v1/{generation}/{name}/{epoch}");
            groups.push(Recording {
                group_ref: name.clone(),
                recording_period_id: URL_SAFE_NO_PAD.encode(Sha256::digest(period)),
                replay_start,
                title,
            });
        }
    }
    Ok(groups)
}

// Once the request has a generation and grant, a changed grant or link
// invalidates the in-flight snapshot. A fresh poll resolves current access.
fn stale_snapshot(error: ApiError) -> ApiError {
    if error.0 == ErrorCode::UnavailableResource {
        ApiError::new(ErrorCode::Unavailable)
    } else {
        error
    }
}

async fn joined_title(
    lease: &AccountLease<ActiveAccount>,
    group: GroupRef,
) -> Result<Option<String>, ApiError> {
    let peer = match group {
        GroupRef::Chat(id) => PeerId::chat(id),
        GroupRef::Supergroup(id) => PeerId::channel(id),
    }
    .ok_or(ApiError::new(ErrorCode::Unavailable))?;
    let observation = lease
        .client()
        .client
        .group_membership_details(peer)
        .await
        .map_err(|error| {
            let error = from_telegram(error);
            match error.0 {
                ErrorCode::RateLimited | ErrorCode::Timeout => error,
                _ => ApiError::new(ErrorCode::Unavailable),
            }
        })?;
    match observation {
        GroupMembership::Joined { title } => Ok(Some(title)),
        GroupMembership::NotJoined => Ok(None),
        GroupMembership::Inconclusive => Err(ApiError::new(ErrorCode::Unavailable)),
    }
}

// Reserve the whole batch so retrying at Retry-After can make progress.
// Cancellation or an early error pays only for checks that were attempted.
pub(super) struct ProbeTokens<'a> {
    limiter: &'a RateLimiter,
    unused: u32,
}

impl<'a> ProbeTokens<'a> {
    pub(super) async fn reserve(
        limiter: &'a RateLimiter,
        count: u32,
        continuation: bool,
        deadline: Instant,
    ) -> Result<Self, ApiError> {
        match limiter.acquire(count).await {
            Ok(()) => {}
            Err(error @ Error::RateLimit { .. }) if continuation => {
                // The HTTP hint rounds up to whole seconds. Use the actual refill
                // time for this one in-request wait against the original deadline.
                let available = limiter
                    .try_available_tokens()
                    .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
                let missing = (f64::from(count) - available).max(0.0);
                let ready = Duration::try_from_secs_f64(missing / limiter.refill_rate())
                    .ok()
                    .and_then(|wait| Instant::now().checked_add(wait));
                let Some(ready) = ready.filter(|time| *time < deadline) else {
                    return Err(from_telegram(error));
                };
                sleep_until(ready).await;
                limiter.acquire(count).await.map_err(from_telegram)?;
            }
            Err(error) => return Err(from_telegram(error)),
        }
        Ok(Self {
            limiter,
            unused: count,
        })
    }

    /// Charge one attempted lookup. Drop refunds only the unattempted suffix.
    pub(super) fn consume(&mut self) {
        self.unused -= 1;
    }
}

impl Drop for ProbeTokens<'_> {
    fn drop(&mut self) {
        if self.unused != 0 {
            self.limiter.refund(self.unused);
        }
    }
}
