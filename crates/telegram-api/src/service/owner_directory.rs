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
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use telegram_core::operations::OperationContext;
use telegram_core::telegram::types::{ChatType, PeerNamespace};
use tokio::time::Instant;

type PageQuery = Result<Query<ListChannels>, QueryRejection>;

// Keep revocation available even if Telegram cannot open the live directory.
pub(super) fn group_send_clients(hosted: &Hosted) -> Vec<Value> {
    let mut clients: Vec<_> = hosted.config.group_text_clients.iter().collect();
    clients.sort_unstable_by_key(|(id, _)| *id);
    clients
        .into_iter()
        .map(|(id, refs)| {
            let mut groups: Vec<_> = refs
                .iter()
                .filter(|group| {
                    hosted.config.sending_enabled && hosted.config.group_send_allowed(id, group)
                })
                .collect();
            groups.sort_unstable();
            let mut client = json!({"id":id,"group_refs":groups});
            if let Some(name) = hosted.config.client_names.get(id) {
                client["name"] = json!(name);
            }
            client
        })
        .collect()
}

enum Directory {
    Channels,
    Groups,
    Conversations(String),
}

pub(super) async fn channels(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: PageQuery,
) -> Result<Json<Value>, ApiError> {
    let Query(page) = query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    list(&state, &headers, page, Directory::Channels).await
}

pub(super) async fn groups(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: PageQuery,
) -> Result<Json<Value>, ApiError> {
    let Query(page) = query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    list(&state, &headers, page, Directory::Groups).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConversationQuery {
    limit: Option<u32>,
    offset: Option<u32>,
    #[serde(default)]
    q: String,
}

pub(super) async fn conversations(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    query: Result<Query<ConversationQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let Query(ConversationQuery { limit, offset, q }) =
        query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    if q.len() > 256 {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    list(
        &state,
        &headers,
        ListChannels { limit, offset },
        Directory::Conversations(q),
    )
    .await
}

async fn list(
    state: &ServiceState,
    headers: &HeaderMap,
    query: ListChannels,
    directory: Directory,
) -> Result<Json<Value>, ApiError> {
    let limit = query.limit.unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    let (_, owner) = state.browser()?.owner_read(headers)?;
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
        state.browser()?.owner_read(headers)?;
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
            Self::Conversations(search) => {
                let page = account
                    .operations
                    .list_conversations(limit, offset, &search, context)
                    .await
                    .map_err(super::http_error::from_telegram)?;
                let mut rows = Vec::with_capacity(page.channels.len());
                for channel in page.channels {
                    let id = channel.id.get();
                    let (reference, group, history) =
                        match (channel.peer_namespace, channel.chat_type) {
                            (Some(PeerNamespace::Chat), ChatType::Group) => {
                                (format!("chat:{id}"), Some(GroupRef::Chat(id)), false)
                            }
                            (Some(PeerNamespace::Channel), ChatType::Supergroup) => (
                                format!("supergroup:{id}"),
                                Some(GroupRef::Supergroup(id)),
                                true,
                            ),
                            (Some(PeerNamespace::Channel), ChatType::Channel) => {
                                (format!("channel:{id}"), None, true)
                            }
                            _ => return Err(ApiError::new(ErrorCode::Unavailable)),
                        };
                    rows.push(json!({"peer_ref":reference, "name":channel.name,
                        "history_eligible":history && hosted.config.channel_eligible(&id.to_string()),
                        "recording_eligible":group.is_some_and(|group| hosted.groups.allows(group)),
                    }));
                }
                let mut ids: Vec<_> = hosted.config.registered_clients.iter().collect();
                ids.sort_unstable();
                let clients: Vec<_> = ids
                    .into_iter()
                    .filter(|id| hosted.authorized_client(id))
                    .map(|id| {
                        let mut client = json!({"id":id});
                        if let Some(name) = hosted.config.client_names.get(id) {
                            client["name"] = json!(name);
                        }
                        client
                    })
                    .collect();
                Ok(json!({"conversations":rows, "total":page.total, "clients":clients}))
            }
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
