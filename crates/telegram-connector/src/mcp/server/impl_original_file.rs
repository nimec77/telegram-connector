//! Download an original attachment and publish it through the private media store.
use super::McpServer;
use super::impl_resources::MAX_RESOURCE_BYTES;
use crate::error::Error;
use crate::mcp::artifacts::StoreError;
use crate::mcp::tools::types::original_file::{
    DownloadMessageFileRequest, DownloadedFile, FileDelivery,
};
use crate::mcp::tools::validation::{parse_message_id, wire_message_id};
use crate::rate_limiter::RateLimiterTrait;
use crate::telegram::TelegramClientTrait;
use crate::telegram::types::OriginalMediaFile;
use std::sync::Arc;

impl<T: TelegramClientTrait + 'static, R: RateLimiterTrait + 'static> McpServer<T, R> {
    pub(super) async fn download_message_file_data(
        &self,
        request: DownloadMessageFileRequest,
    ) -> Result<DownloadedFile, Error> {
        let store = Arc::clone(
            self.media_artifacts
                .as_ref()
                .ok_or(Error::ArtifactUnavailable)?,
        );
        let export = request.delivery != FileDelivery::Resource;
        if export && !self.media_artifacts_config.file_export_enabled {
            return Err(Error::InvalidInput("Media file export is disabled".into()));
        }
        let message_id = parse_message_id(request.message_id)?;
        let wire_id = wire_message_id(message_id)?;
        let mut max_bytes = self.media_artifacts_config.max_total_bytes;
        if !export {
            max_bytes = max_bytes.min(MAX_RESOURCE_BYTES as u64);
        }
        let (deadline, context) = self.media_context()?;
        let OriginalMediaFile {
            channel_id,
            peer_namespace,
            media_type,
            mime_type,
            file_name,
            bytes,
            lease,
        } = self
            .account_operations()
            .download_file_by_reference(
                &request.channel_id,
                wire_id,
                max_bytes,
                self.media_download_cost,
                &context,
            )
            .await?;
        let deadline = lease
            .as_ref()
            .map_or(deadline, |lease| deadline.earlier(lease.deadline()));
        let job = crate::mcp::runtime::image_job(move || {
            // A started write can outlive this request's deadline or cancellation.
            let _lease = lease;
            let (stored, pin) =
                store
                    .insert_original(&bytes, &mime_type)
                    .map_err(|error| match error {
                        StoreError::TooLarge => Error::ArtifactTooLarge,
                        _ => Error::ArtifactUnavailable,
                    })?;
            let file_path = if export {
                let Some(path) = stored.path.to_str() else {
                    store
                        .remove(&stored.uri)
                        .map_err(|_| Error::ArtifactUnavailable)?;
                    return Err(Error::ArtifactUnavailable);
                };
                Some(path.to_owned())
            } else {
                None
            };
            Ok(DownloadedFile {
                channel_id: channel_id.into(),
                peer_namespace,
                message_id: message_id.get(),
                media_type,
                mime_type,
                file_name,
                size_bytes: stored.size_bytes,
                expires_at: stored.expires_at,
                resource_uri: (request.delivery != FileDelivery::File).then_some(stored.uri),
                resource_content_index: None,
                file_path,
                pin,
            })
        });
        deadline
            .run(job)
            .await?
            .map_err(|_| Error::Internal("media storage task failed"))?
    }
}
