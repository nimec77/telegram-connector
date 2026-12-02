//! Wire types for an original Telegram attachment held in the private artifact store.
use super::canonical::ChannelId;
use super::contract::WireData;
use super::serde_helpers::{flexible_i64, flexible_string};
use crate::error::Error;
use crate::mcp::artifacts::ArtifactPin;
use crate::telegram::types::{MediaType, PeerNamespace};
use rmcp::model::{CallToolResult, ContentBlock, Resource};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Default, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub(crate) enum FileDelivery {
    #[default]
    Resource,
    File,
    ResourceAndFile,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DownloadMessageFileRequest {
    /// Source channel username or positive numeric ID.
    #[serde(deserialize_with = "flexible_string")]
    pub channel_id: String,
    /// Positive message ID within the source channel.
    #[serde(deserialize_with = "flexible_i64")]
    pub message_id: i64,
    /// Defaults to a private resource. File delivery requires local export permission.
    #[serde(default)]
    pub delivery: FileDelivery,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct DownloadedFile {
    pub channel_id: ChannelId,
    pub peer_namespace: PeerNamespace,
    pub message_id: i64,
    pub media_type: MediaType,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub size_bytes: usize,
    pub expires_at: crate::UtcTimestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_content_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip)]
    pub pin: Arc<ArtifactPin>,
}

impl WireData for DownloadedFile {
    type Canonical = Self;

    fn canonical(mut self) -> Result<(Self, Vec<ContentBlock>), Error> {
        if !self.pin.is_deliverable() {
            return Err(Error::ArtifactUnavailable);
        }
        let mut blocks = Vec::new();
        if let Some(uri) = &self.resource_uri {
            self.resource_content_index = Some(1);
            blocks.push(ContentBlock::resource_link(
                Resource::new(uri, "Original Telegram attachment")
                    .with_mime_type(&self.mime_type)
                    .with_size(self.size_bytes as u64),
            ));
        }
        Ok((self, blocks))
    }

    fn legacy(self) -> Result<CallToolResult, Error> {
        Err(Error::InvalidInput(
            "Original downloads require canonical output".into(),
        ))
    }
}
