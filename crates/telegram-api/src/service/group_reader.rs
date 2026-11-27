//! Same-origin browser reads of messages retained by group recording.

use super::authorization::ReadAccess;
use super::group_journal::{MessagePageResult, valid_message_cursor};
use super::{ApiError, ServiceState, group_changes};
use crate::contracts::ErrorCode;
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use serde::Deserialize;
use std::sync::Arc;
use tokio::time::sleep_until;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameters {
    before: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn messages(
    State(state): State<Arc<ServiceState>>,
    Path(name): Path<String>,
    query: Result<Query<Parameters>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // ReadAccess resolves a same-origin browser session in the absence of a bearer.
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    let access = ReadAccess::authorize(&state, &headers).await?;
    let Query(query) = query.map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
    let group = name
        .parse()
        .map_err(|()| ApiError::new(ErrorCode::InvalidRequest))?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) || !query.before.as_deref().is_none_or(valid_message_cursor) {
        return Err(ApiError::new(ErrorCode::InvalidRequest));
    }
    group_changes::require_group(&access, group, &name)?;
    let read = async {
        let start = group_changes::recording(&access, &name).await?;
        let lease = access.lease().await?;
        let fetch = async {
            group_changes::require_membership(&lease, group).await?;
            let page = access
                .hosted
                .groups
                .journal()?
                .messages(
                    access.generation.id(),
                    &group_changes::cursor_binding(&access)?,
                    &name,
                    start,
                    query.before.as_deref(),
                    limit,
                )
                .await?;
            let response = match page {
                MessagePageResult::Page(page) => Json(page).into_response(),
                MessagePageResult::Expired => (
                    StatusCode::GONE,
                    Json(serde_json::json!({"error": {"code": "cursor_expired"}})),
                )
                    .into_response(),
                MessagePageResult::InvalidCursor => {
                    return Err(ApiError::new(ErrorCode::InvalidRequest));
                }
            };
            let _guard = access.hosted.transition.lock().await;
            if group_changes::recording(&access, &name).await? != start {
                return Err(ApiError::new(ErrorCode::UnavailableResource));
            }
            access.reader_response(response).await
        };
        tokio::select! {
            biased;
            _ = lease.revocation().cancelled() => Err(ApiError::new(ErrorCode::UnavailableResource)),
            result = fetch => result,
        }
    };
    tokio::select! {
        biased;
        _ = sleep_until(access.credential_deadline()) => Err(ApiError::new(ErrorCode::Unauthenticated)),
        _ = sleep_until(access.opening_context().deadline()) => Err(ApiError::new(ErrorCode::Timeout)),
        _ = access.hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        result = read => result,
    }
}
