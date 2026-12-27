//! Owner-managed group recording, independent of per-client replay grants.

use super::accounts::{Hosted, require_owner};
use super::group_journal::PeriodOrigin;
use super::http_error::from_telegram;
use super::storage::{AccountGeneration, RecordingSettings, RecordingStart, StorageError};
use super::{ApiError, ServiceState};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::identity::VerifiedIdentity;
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use telegram_core::operations::OperationContext;
use telegram_core::rate_limiter::RateLimiterTrait as _;

const MAX_RECORDINGS: usize = 20;

#[derive(Serialize)]
pub(super) struct View {
    generation: String,
    revision: u64,
    group_refs: Vec<String>,
}

impl View {
    fn new(generation: &AccountGeneration, settings: RecordingSettings) -> Self {
        Self {
            generation: generation.id().to_owned(),
            revision: settings.revision,
            group_refs: settings.groups.into_keys().collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    generation: String,
    expected_revision: u64,
    group_refs: Vec<String>,
}

async fn active(
    hosted: &Hosted,
    identity: &VerifiedIdentity,
) -> Result<AccountGeneration, ApiError> {
    let principal = identity.principal();
    hosted
        .store
        .active(principal.issuer(), principal.subject())
        .await?
        .ok_or(ApiError::new(ErrorCode::UnavailableResource))
}

pub(super) async fn get(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<View>, ApiError> {
    let (_, owner) = state.browser()?.owner_read(&headers)?;
    require_owner(&owner.identity)?;
    let hosted = state.hosted()?;
    let generation = active(hosted, &owner.identity).await?;
    let settings = hosted.store.recordings(&generation).await?;
    Ok(Json(View::new(&generation, settings)))
}

pub(super) async fn put(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<Update>, JsonRejection>,
) -> Result<Json<View>, ApiError> {
    let (_, owner) = state.browser()?.owner_mutation(&headers)?;
    let Json(body) = body.map_err(super::json_error)?;
    let hosted = state.hosted()?;
    let deadline = super::request_deadline();
    let context = OperationContext::new(deadline, hosted.cancellation.child_token());
    tokio::select! {
        biased;
        _ = hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        _ = tokio::time::sleep_until(deadline) => Err(ApiError::new(ErrorCode::Timeout)),
        result = update(hosted, &owner.identity, body, &context, || {
            state.browser()?.owner_mutation(&headers).map(|_| ())
        }) => result.map(Json),
    }
}

async fn update(
    hosted: &Hosted,
    identity: &VerifiedIdentity,
    request: Update,
    context: &OperationContext,
    current_owner: impl FnOnce() -> Result<(), ApiError>,
) -> Result<View, ApiError> {
    let generation = active(hosted, identity).await?;
    let previous = hosted.store.recordings(&generation).await?;
    if generation.id() != request.generation || previous.revision != request.expected_revision {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    if request.group_refs.len() > MAX_RECORDINGS {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let revision = previous
        .revision
        .checked_add(1)
        .ok_or(ApiError::new(ErrorCode::Conflict))?;
    let mut groups = BTreeMap::new();
    let mut additions = HashSet::new();
    for name in request.group_refs {
        let group: GroupRef = name
            .parse()
            .map_err(|()| ApiError::new(ErrorCode::InvalidRequest))?;
        if let Some(start) = previous.groups.get(&name) {
            groups.insert(name, *start);
        } else {
            if !hosted.groups.allows(group) {
                return Err(ApiError::new(ErrorCode::UnavailableResource));
            }
            additions.insert(group);
        }
    }

    // Removal remains possible when Telegram is unreachable or membership was lost.
    let lease = if additions.is_empty() {
        None
    } else {
        Some(hosted.lease(identity, &generation, context).await?)
    };
    let mut validated_before = None;
    if let Some(lease) = &lease {
        if let Some(capture) = &lease.client().capture {
            validated_before = Some(capture.membership_losses().await);
        }
        for &group in &additions {
            lease.limiter().acquire(1).await.map_err(from_telegram)?;
            let probe = async {
                match group {
                    GroupRef::Chat(id) => lease.client().client.recording_basic_group_pts(id).await,
                    GroupRef::Supergroup(id) => {
                        lease.client().client.joined_supergroup_pts(id).await
                    }
                }
            };
            let pts = tokio::select! {
                biased;
                _ = lease.revocation().cancelled() => return Err(ApiError::new(ErrorCode::UnavailableResource)),
                result = probe => result.map_err(from_telegram)?.ok_or(ApiError::new(ErrorCode::UnavailableResource))?,
            };
            groups.insert(
                group.to_string(),
                RecordingStart {
                    epoch: revision,
                    pts,
                    started_at: Some(telegram_core::UtcTimestamp::now().unix_seconds()),
                },
            );
        }
    }

    let _transition = hosted.transition.lock().await;
    current_owner()?;
    if lease
        .as_ref()
        .is_some_and(|lease| lease.cancellation().is_cancelled())
    {
        return Err(ApiError::new(ErrorCode::UnavailableResource));
    }
    let settings = RecordingSettings { revision, groups };
    let new_periods: Vec<_> = additions
        .iter()
        .map(|group| (group.to_string(), revision))
        .collect();
    let persist = async {
        if !new_periods.is_empty() {
            // Both validations and Telegram probes preceded the transition lock.
            // A stale save must never replace a newer active period's marker.
            if hosted.store.recordings(&generation).await?.revision != request.expected_revision {
                return Err(StorageError::Conflict);
            }
            hosted
                .groups
                .journal()?
                .start_periods(generation.id(), &new_periods, PeriodOrigin::Selection)
                .await?;
        }
        hosted
            .store
            .save_recordings(&generation, request.expected_revision, &settings)
            .await
    };
    if let Some(capture) = hosted.groups.capture(generation.id())? {
        capture
            .replace_selection(
                settings.selected(&hosted.groups)?,
                additions,
                validated_before,
                persist,
            )
            .await?;
    } else {
        persist.await?;
    }
    hosted.groups.consent_changes.send_replace(());
    Ok(View::new(&generation, settings))
}
