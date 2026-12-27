//! Generation-bound owner consent for personal supergroup text.

use super::accounts::{Hosted, require_owner};
use super::authorization::ReadAccess;
use super::storage::{StorageError, changed, db_failure, integer};
use super::{AccountGeneration, AccountStore, ApiError, ServiceState};
use crate::contracts::groups::GroupRef;
use crate::contracts::{ErrorCode, GroupSendContext, GroupSendGrant, ReplaceGroupSendGrant};
use crate::identity::VerifiedIdentity;
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use libsql::params;
use std::sync::Arc;
use telegram_core::operations::OperationContext;
use telegram_core::telegram::types::{ChatType, PeerNamespace};

#[cfg(test)]
mod tests;

fn validate_groups(groups: &[String]) -> Result<(), StorageError> {
    if groups.len() > 20
        || groups.windows(2).any(|pair| pair[0] >= pair[1])
        || groups
            .iter()
            .any(|group| !matches!(group.parse(), Ok(GroupRef::Supergroup(_))))
    {
        return Err(StorageError::InvalidGrant);
    }
    Ok(())
}

impl AccountStore {
    pub(super) async fn load_group_send_grant(
        &self,
        generation: &AccountGeneration,
        client: &str,
    ) -> Result<(GroupSendGrant, Option<i64>), StorageError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT a.telegram_id, coalesce(g.revision, 0), coalesce(g.group_refs, '[]')
             FROM generations a LEFT JOIN group_send_grants g ON g.generation=a.id AND g.client=?2
             WHERE a.id=?1 AND a.state='active'",
                params![generation.id(), client],
            )
            .await
            .map_err(db_failure)?;
        let row = rows
            .next()
            .await
            .map_err(db_failure)?
            .ok_or(StorageError::Missing)?;
        let group_refs: Vec<String> =
            serde_json::from_str(&row.get::<String>(2).map_err(db_failure)?)
                .map_err(|_| StorageError::Unavailable)?;
        validate_groups(&group_refs).map_err(|_| StorageError::Unavailable)?;
        let grant = GroupSendGrant {
            generation: generation.id().to_owned(),
            revision: row.get(1).map_err(db_failure)?,
            group_refs,
        };
        Ok((grant, row.get(0).map_err(db_failure)?))
    }

    pub(super) async fn replace_group_send_grant(
        &self,
        generation: &AccountGeneration,
        client: &str,
        mut update: ReplaceGroupSendGrant,
    ) -> Result<GroupSendGrant, StorageError> {
        if update.generation != generation.id() {
            return Err(StorageError::Conflict);
        }
        update.group_refs.sort_unstable();
        validate_groups(&update.group_refs)?;
        let encoded =
            serde_json::to_string(&update.group_refs).map_err(|_| StorageError::InvalidGrant)?;
        let revision = update
            .expected_revision
            .checked_add(1)
            .ok_or(StorageError::InvalidGrant)?;
        let db = self.db.lock().await;
        let count = db.execute(
            "INSERT INTO group_send_grants(generation, client, revision, group_refs)
             SELECT ?1, ?2, ?3, ?4 WHERE EXISTS
                (SELECT 1 FROM generations WHERE id=?1 AND state='active')
                AND coalesce((SELECT revision FROM group_send_grants WHERE generation=?1 AND client=?2), 0)=?5
             ON CONFLICT(generation, client) DO UPDATE SET
                revision=excluded.revision, group_refs=excluded.group_refs",
            params![
                generation.id(),
                client,
                integer(revision)?,
                encoded,
                integer(update.expected_revision)?
            ],
        ).await.map_err(db_failure)?;
        changed(count)?;
        Ok(GroupSendGrant {
            generation: update.generation,
            revision,
            group_refs: update.group_refs,
        })
    }
}

async fn owner_generation(
    hosted: &Hosted,
    identity: &VerifiedIdentity,
    client: &str,
) -> Result<AccountGeneration, ApiError> {
    require_owner(identity)?;
    if !hosted.config.group_text_clients.contains_key(client) {
        return Err(ApiError::new(ErrorCode::UnavailableResource));
    }
    let principal = identity.principal();
    hosted
        .store
        .active(principal.issuer(), principal.subject())
        .await?
        .ok_or(ApiError::new(ErrorCode::UnavailableResource))
}

pub(super) async fn grant(
    State(state): State<Arc<ServiceState>>,
    Path(client): Path<String>,
    headers: HeaderMap,
) -> Result<Json<GroupSendGrant>, ApiError> {
    let (_, owner) = state.browser()?.owner(&headers)?;
    let hosted = state.hosted()?;
    let generation = owner_generation(hosted, &owner.identity, &client).await?;
    let (grant, _) = hosted
        .store
        .load_group_send_grant(&generation, &client)
        .await?;
    Ok(Json(grant))
}

pub(super) async fn update_grant(
    State(state): State<Arc<ServiceState>>,
    Path(client): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ReplaceGroupSendGrant>, JsonRejection>,
) -> Result<Json<GroupSendGrant>, ApiError> {
    let (_, owner) = state.browser()?.owner_mutation(&headers)?;
    let Json(mut update) = body.map_err(super::json_error)?;
    let hosted = state.hosted()?;
    let generation = owner_generation(hosted, &owner.identity, &client).await?;
    let (previous, id) = hosted
        .store
        .load_group_send_grant(&generation, &client)
        .await?;
    if update.generation != previous.generation || update.expected_revision != previous.revision {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    update.group_refs.sort_unstable();
    validate_groups(&update.group_refs)?;
    let additions: Vec<_> = update
        .group_refs
        .iter()
        .filter(|group| !previous.group_refs.contains(group))
        .collect();
    if !additions.is_empty() {
        if !hosted.config.sending_enabled
            || id.is_none_or(|value| value <= 0)
            || additions
                .iter()
                .any(|group| !hosted.config.group_send_allowed(&client, group))
        {
            return Err(ApiError::new(ErrorCode::UnavailableResource));
        }
        check_joined(hosted, &generation, &owner.identity, additions).await?;
    }

    // Membership I/O must never block a revocation. The final CAS also checks the link is active.
    let _transition = hosted.transition.lock().await;
    state.browser()?.owner_mutation(&headers)?;
    let grant = hosted
        .store
        .replace_group_send_grant(&generation, &client, update)
        .await?;
    Ok(Json(grant))
}

async fn check_joined(
    hosted: &Hosted,
    generation: &AccountGeneration,
    identity: &VerifiedIdentity,
    mut remaining: Vec<&String>,
) -> Result<(), ApiError> {
    let deadline = super::request_deadline();
    let opening = OperationContext::new(deadline, hosted.cancellation.child_token());
    let lease = hosted.lease(identity, generation, &opening).await?;
    let context = OperationContext::new(deadline, lease.cancellation().child_token());
    let mut offset = 0;
    loop {
        let page = lease
            .client()
            .operations
            .list_groups(100, offset, &context)
            .await
            .map_err(super::http_error::from_telegram)?;
        for group in &page.channels {
            if group.peer_namespace == Some(PeerNamespace::Channel)
                && group.chat_type == ChatType::Supergroup
            {
                let reference = GroupRef::Supergroup(group.id.get()).to_string();
                remaining.retain(|entry| **entry != reference);
            }
        }
        if remaining.is_empty() {
            return Ok(());
        }
        offset = offset.saturating_add(page.channels.len() as u32);
        if page.channels.is_empty() || offset as usize >= page.total {
            return Err(ApiError::new(ErrorCode::UnavailableResource));
        }
    }
}

/// Caller holds the local transition lock through use of this snapshot.
pub(super) async fn effective_context(access: &ReadAccess) -> Result<GroupSendContext, ApiError> {
    let client = access.identity.client_id();
    let (mut grant, id) = access
        .hosted
        .store
        .load_group_send_grant(&access.generation, client)
        .await?;
    grant
        .group_refs
        .retain(|group| access.hosted.config.group_send_allowed(client, group));
    if !access.hosted.config.sending_enabled || grant.group_refs.is_empty() {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    let sender = id
        .filter(|value| *value > 0)
        .ok_or(ApiError::new(ErrorCode::UnavailableResource))?;
    Ok(GroupSendContext {
        telegram_user_id: sender.to_string(),
        generation: grant.generation,
        revision: grant.revision,
        group_refs: grant.group_refs,
    })
}

pub(super) async fn context(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Json<GroupSendContext>, ApiError> {
    let access = ReadAccess::direct_group_send(&state, &headers).await?;
    let _transition = access.current().await?;
    let snapshot = effective_context(&access).await?;
    access.revalidate().await?;
    Ok(Json(snapshot))
}
