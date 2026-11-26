//! Joined channel and group directories for the signed-in account owner.

use super::accounts::{ActiveAccount, Hosted, require_owner};
use super::{ApiError, ServiceState};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::contracts::hosted_tools::ListChannels;
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use telegram_core::operations::OperationContext;
use telegram_core::telegram::types::PeerNamespace;
use tokio::time::Instant;

type PageQuery = Result<Query<ListChannels>, QueryRejection>;

enum Directory {
    Channels,
    Groups,
}

pub(super) async fn channels(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: PageQuery,
) -> Result<Json<Value>, ApiError> {
    list(&state, &headers, query, Directory::Channels).await
}

pub(super) async fn groups(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: PageQuery,
) -> Result<Json<Value>, ApiError> {
    list(&state, &headers, query, Directory::Groups).await
}

async fn list(
    state: &ServiceState,
    headers: &HeaderMap,
    query: PageQuery,
    directory: Directory,
) -> Result<Json<Value>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    let limit = query.limit.unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let (_, owner) = state.browser.owner_read(headers)?;
    require_owner(&owner.identity)?;
    let hosted = state.hosted()?;
    let principal = owner.identity.principal();
    let deadline = super::request_deadline()
        .min(Instant::now() + Duration::from_secs(hosted.config.request_seconds));
    let read = async {
        let generation = hosted
            .store
            .active(principal.issuer(), principal.subject())
            .await?
            .ok_or(ApiError::new(ErrorCode::UnavailableResource))?;
        let opening = OperationContext::new(deadline, hosted.cancellation.child_token());
        let lease = hosted.lease(&owner.identity, &generation, &opening).await?;
        let context = OperationContext::new(deadline, lease.cancellation().child_token());
        let mut page = directory
            .page(
                hosted,
                lease.client(),
                limit,
                query.offset.unwrap_or(0),
                &context,
            )
            .await?;
        let _transition = hosted.transition.lock().await;
        let current = hosted
            .store
            .active(principal.issuer(), principal.subject())
            .await?;
        if current.as_ref() != Some(&generation) || lease.cancellation().is_cancelled() {
            return Err(ApiError::new(ErrorCode::UnavailableResource));
        }
        state.browser.owner_read(headers)?;
        page["generation"] = json!(generation.id());
        Ok(Json(page))
    };
    tokio::time::timeout_at(deadline, read)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Timeout))?
}

impl Directory {
    async fn page(
        self,
        hosted: &Hosted,
        account: &ActiveAccount,
        limit: u32,
        offset: u32,
        context: &OperationContext,
    ) -> Result<Value, ApiError> {
        match self {
            Self::Channels => {
                let page = account
                    .operations
                    .list_channels(
                        limit,
                        offset,
                        |channel| {
                            channel.is_subscribed
                                && channel.peer_namespace == Some(PeerNamespace::Channel)
                        },
                        context,
                    )
                    .await
                    .map_err(super::http_error::from_telegram)?;
                let rows: Vec<_> = page
                    .channels
                    .into_iter()
                    .map(|channel| {
                        let eligible = hosted.config.channel_eligible(&channel.id.to_string());
                        let mut row = super::channels::channel_json(channel);
                        row["eligible"] = Value::Bool(eligible);
                        row
                    })
                    .collect();
                Ok(json!({"channels":rows, "total":page.total}))
            }
            Self::Groups => {
                let page = account
                    .operations
                    .list_groups(limit, offset, context)
                    .await
                    .map_err(super::http_error::from_telegram)?;
                let mut rows = Vec::with_capacity(page.channels.len());
                for channel in page.channels {
                    let group = match channel.peer_namespace {
                        Some(PeerNamespace::Chat) => GroupRef::Chat(channel.id.get()),
                        Some(PeerNamespace::Channel) => GroupRef::Supergroup(channel.id.get()),
                        _ => return Err(ApiError::new(ErrorCode::Unavailable)),
                    };
                    rows.push(json!({
                        "group_ref":group.to_string(), "name":channel.name,
                        "eligible":hosted.groups.allows(group),
                    }));
                }
                Ok(json!({"groups":rows, "total":page.total}))
            }
        }
    }
}

#[cfg(test)]
mod tests;
