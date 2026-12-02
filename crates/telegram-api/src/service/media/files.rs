//! Publish an original attachment within the authorized request and download deadlines.

use super::{MediaFormat, MediaOwner, TTL};
use crate::contracts::hosted_tools::{DownloadFile, OriginalFile};
use crate::contracts::{ErrorCode, MAX_ORIGINAL_FILE_BYTES};
use crate::service::authorization::ReadAccess;
use crate::service::http_error::from_telegram;
use crate::service::{ApiError, ServiceState, json_error};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use tokio::time::Instant;

pub(in crate::service) async fn create_file(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    request: Result<Json<DownloadFile>, JsonRejection>,
) -> Result<Response, ApiError> {
    let access = ReadAccess::authorize(&state, &headers).await?;
    let Json(request) = request.map_err(json_error)?;
    let channel = super::granted_channel(&access, &request.channel_id)?;
    let message_id = i32::try_from(request.message_id)
        .ok()
        .filter(|id| *id > 0)
        .ok_or(ApiError::new(ErrorCode::InvalidRequest))?;
    let store = &access.hosted.media;
    let _admitted = store
        .active_downloads
        .try_acquire()
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?;
    let lease = access.lease().await?;
    let config = &access.hosted.config;
    let file = lease
        .client()
        .operations
        .download_joined_file(
            channel,
            message_id,
            config
                .telegram
                .max_download_bytes
                .min(MAX_ORIGINAL_FILE_BYTES as u64),
            config.rate_limiting.media_download_cost,
            &access.context(&lease),
        )
        .await
        .map_err(from_telegram)?;
    let mime = HeaderValue::from_str(&file.mime_type)
        .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
    let _transition = access.current().await?;
    let size_bytes = file.bytes.len();
    let handle = store.insert(
        &MediaOwner::current(&access),
        channel,
        MediaFormat::Original(mime),
        file.bytes,
        access.credential_deadline().min(Instant::now() + TTL),
    )?;
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(OriginalFile {
            channel_id: request.channel_id,
            message_id: request.message_id,
            handle,
            mime_type: file.mime_type,
            media_type: file.media_type,
            file_name: file.file_name,
            size_bytes,
        }),
    )
        .into_response())
}
