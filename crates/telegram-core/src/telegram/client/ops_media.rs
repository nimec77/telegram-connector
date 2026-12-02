//! Single and ordered streaming media downloads, sharing one operation deadline.
mod original;

use super::TelegramClient;
use super::guard::require_found;
use super::resolve::{peer_to_ref, validate_channel_identifier};
use crate::error::Error;
use crate::telegram::converters::{
    convert_media_to_type, extract_video_info, select_size_candidate, size_candidates,
};
use crate::telegram::media_pipeline::{self, MediaDeadline};
use crate::telegram::timeout::with_timeout;
use crate::telegram::types::media::validate_file_request;
use crate::telegram::types::{
    MediaBatch, MediaDownload, MediaFetchError, MediaType, OriginalMediaFile,
};
use futures::{Stream, StreamExt as _, TryStreamExt as _};
use grammers_client::media::Media;

impl TelegramClient {
    pub(super) async fn download_message_media_impl(
        &self,
        channel_ref: &str,
        message_id: i32,
        max_dimension: u32,
    ) -> Result<MediaDownload, Error> {
        validate_channel_identifier(channel_ref)?;
        let deadline = MediaDeadline::try_new(self.timeouts.download_secs)?;
        deadline
            .run(async {
                let peer = self.resolve_peer(channel_ref).await?;
                let peer_ref = peer_to_ref(&peer).await?;
                let message = self
                    .fetch_media_message(peer_ref, channel_ref, message_id)
                    .await?;
                let lease = media_pipeline::acquire_raw(self.max_download_bytes, deadline).await?;
                let mut image = download_visual_media(
                    &self.client,
                    self.timeouts.download_secs,
                    self.max_download_bytes,
                    message,
                    channel_ref,
                    message_id,
                    max_dimension,
                )
                .await?;
                if image.bytes.capacity() as u64 > self.max_download_bytes {
                    return Err(Error::MediaTooLarge {
                        size_bytes: image.bytes.capacity() as u64,
                        max_bytes: self.max_download_bytes,
                    });
                }
                lease.record_retained(image.bytes.capacity());
                image.lease = Some(lease);
                Ok(image)
            })
            .await?
    }

    async fn fetch_media_message(
        &self,
        peer: grammers_session::types::PeerRef,
        channel_ref: &str,
        message_id: i32,
    ) -> Result<grammers_client::message::Message, Error> {
        let messages = with_timeout("get_messages_by_id", self.timeouts.history_secs, async {
            self.client
                .get_messages_by_id(peer, &[message_id])
                .await
                .map_err(|error| {
                    Error::TelegramApi(format!("Failed to get media messages: {error}"))
                })
        })
        .await?;
        require_found(
            messages.into_iter().next().flatten(),
            channel_ref,
            message_id,
        )
    }

    pub(super) async fn download_message_file_impl(
        &self,
        channel_ref: &str,
        message_id: i32,
        max_bytes: u64,
    ) -> Result<OriginalMediaFile, Error> {
        validate_channel_identifier(channel_ref)?;
        validate_file_request(message_id, max_bytes)?;
        let deadline = MediaDeadline::try_new(self.timeouts.download_secs)?;
        deadline
            .run(async {
                let peer = self.resolve_peer(channel_ref).await?;
                let peer_ref = peer_to_ref(&peer).await?;
                self.download_file_for_peer(peer_ref, channel_ref, message_id, max_bytes, deadline)
                    .await
            })
            .await?
    }

    async fn download_file_for_peer(
        &self,
        peer: grammers_session::types::PeerRef,
        channel_ref: &str,
        message_id: i32,
        max_bytes: u64,
        deadline: MediaDeadline,
    ) -> Result<OriginalMediaFile, Error> {
        let message = self
            .fetch_media_message(peer, channel_ref, message_id)
            .await?;
        if message.peer_id() != peer.id || message.id() != message_id {
            return Err(Error::UnsupportedPeer);
        }
        original::download_attachment(
            &self.client,
            peer.id,
            message.media(),
            max_bytes.min(self.max_download_bytes),
            deadline,
        )
        .await
    }

    // Compatibility collection for Rust consumers. The caller owns retained batch
    // memory; production MCP uses the lazy pipeline below and keeps every lease.
    pub(super) async fn download_messages_media_impl(
        &self,
        channel_ref: &str,
        message_ids: &[i32],
        max_dimension: u32,
    ) -> Result<MediaBatch, Error> {
        let batch = self
            .download_messages_media_pipeline_impl(channel_ref, message_ids, max_dimension)
            .await?;
        let channel_id = batch.channel_id;
        let peer_namespace = batch.peer_namespace;
        let deadline = batch.deadline;
        let outcomes = batch
            .into_stream()
            .map(|mut outcome| {
                if let Ok(image) = &mut outcome.result {
                    image.lease = None;
                }
                outcome
            })
            .collect()
            .await;
        Ok(MediaBatch {
            channel_id,
            peer_namespace,
            outcomes,
            stream: None,
            deadline,
        })
    }

    pub(super) async fn download_messages_media_pipeline_impl(
        &self,
        channel_ref: &str,
        message_ids: &[i32],
        max_dimension: u32,
    ) -> Result<MediaBatch, Error> {
        validate_channel_identifier(channel_ref)?;
        let deadline = MediaDeadline::try_new(self.timeouts.download_secs)?;
        deadline
            .run(async {
                // One resolution and one shared fetch; the lazy stream never repeats them.
                let peer = self.resolve_peer(channel_ref).await?;
                let peer_ref = peer_to_ref(&peer).await?;
                self.download_media_for_peer(
                    channel_ref,
                    message_ids,
                    max_dimension,
                    deadline,
                    &peer,
                    peer_ref,
                )
                .await
            })
            .await?
    }

    async fn download_media_for_peer(
        &self,
        channel_ref: &str,
        message_ids: &[i32],
        max_dimension: u32,
        deadline: MediaDeadline,
        peer: &grammers_client::peer::Peer,
        peer_ref: grammers_session::types::PeerRef,
    ) -> Result<MediaBatch, Error> {
        let messages = with_timeout("get_messages_by_id", self.timeouts.history_secs, async {
            self.client
                .get_messages_by_id(peer_ref, message_ids)
                .await
                .map_err(|error| {
                    Error::TelegramApi(format!("Failed to get media messages: {error}"))
                })
        })
        .await?;
        debug_assert_eq!(
            messages.len(),
            message_ids.len(),
            "grammers must return one slot per requested id"
        );
        let jobs = message_ids
            .iter()
            .copied()
            .zip(messages.into_iter().chain(std::iter::repeat_with(|| None)))
            .map(|(id, message)| (id, (id, message)))
            .collect();
        let client = self.client.clone();
        let channel_reference = channel_ref.to_owned();
        let download_secs = self.timeouts.download_secs;
        let max_bytes = self.max_download_bytes;
        let stream = media_pipeline::media_stream(jobs, deadline, max_bytes, move |(id, slot)| {
            let client = client.clone();
            let channel_reference = channel_reference.clone();
            async move {
                let message = require_found(slot, &channel_reference, id)
                    .map_err(|_| MediaFetchError::NotFound)?;
                if message.peer_id() != peer_ref.id {
                    return Err(MediaFetchError::Failed(Error::UnsupportedPeer));
                }
                download_visual_media(
                    &client,
                    download_secs,
                    max_bytes,
                    message,
                    &channel_reference,
                    id,
                    max_dimension,
                )
                .await
                .map_err(|error| match error {
                    Error::NoVisualMedia { media_type } => {
                        MediaFetchError::NoVisualMedia { media_type }
                    }
                    other => MediaFetchError::Failed(other),
                })
            }
        });
        Ok(MediaBatch {
            channel_id: crate::telegram::converters::channel_identity(peer)
                .ok_or(Error::UnsupportedPeer)?
                .id,
            peer_namespace: crate::telegram::converters::peer_namespace(peer),
            outcomes: Vec::new(),
            stream: Some(stream),
            deadline: Some(deadline),
        })
    }
}

#[cfg(feature = "image-preview")]
#[async_trait::async_trait]
impl crate::operations::JoinedMediaSource for TelegramClient {
    async fn verify_media_channel(
        &self,
        channel_id: crate::telegram::types::ChannelId,
    ) -> Result<(), Error> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(source) = &self.media_source {
            return source.verify_media_channel(channel_id).await;
        }
        self.joined_channel_peers(
            &[channel_id],
            super::stream_source::JoinedChannelKind::BroadcastOrSupergroup,
        )
        .await
        .map(|_| ())
    }

    async fn joined_file(
        &self,
        channel_id: crate::telegram::types::ChannelId,
        message_id: i32,
        max_bytes: u64,
    ) -> Result<OriginalMediaFile, Error> {
        validate_file_request(message_id, max_bytes)?;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(source) = &self.media_source {
            return source.joined_file(channel_id, message_id, max_bytes).await;
        }
        let deadline = MediaDeadline::try_new(self.timeouts.download_secs)?;
        deadline
            .run(async {
                let joined = self
                    .joined_channel_peers(
                        &[channel_id],
                        super::stream_source::JoinedChannelKind::BroadcastOrSupergroup,
                    )
                    .await?
                    .remove(&channel_id)
                    .ok_or_else(|| Error::ChannelNotFound(channel_id.to_string()))?;
                self.download_file_for_peer(
                    joined.reference,
                    &channel_id.to_string(),
                    message_id,
                    max_bytes,
                    deadline,
                )
                .await
            })
            .await?
    }

    async fn joined_media(
        &self,
        channel_id: crate::telegram::types::ChannelId,
        message_ids: &[i32],
        max_dimension: u32,
    ) -> Result<MediaBatch, Error> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(source) = &self.media_source {
            return source
                .joined_media(channel_id, message_ids, max_dimension)
                .await;
        }
        let deadline = MediaDeadline::try_new(self.timeouts.download_secs)?;
        deadline
            .run(async {
                let peer = self
                    .joined_channel_peers(
                        &[channel_id],
                        super::stream_source::JoinedChannelKind::BroadcastOrSupergroup,
                    )
                    .await?
                    .remove(&channel_id)
                    .ok_or_else(|| Error::ChannelNotFound(channel_id.to_string()))?;
                self.download_media_for_peer(
                    &channel_id.to_string(),
                    message_ids,
                    max_dimension,
                    deadline,
                    &peer.peer,
                    peer.reference,
                )
                .await
            })
            .await?
    }
}

/// Only message values consumed by media policy; upstream PeerMap remains opaque.
struct VisualMediaMessage {
    media: Option<Media>,
    caption: Option<String>,
    peer_id: grammers_session::types::PeerId,
}
impl From<grammers_client::message::Message> for VisualMediaMessage {
    fn from(message: grammers_client::message::Message) -> Self {
        let caption = match message.text() {
            "" => None,
            text => Some(text.to_owned()),
        };
        Self {
            media: message.media(),
            caption,
            peer_id: message.peer_id(),
        }
    }
}

async fn download_visual_media(
    client: &grammers_client::Client,
    download_secs: u64,
    max_download_bytes: u64,
    msg: impl Into<VisualMediaMessage> + Send,
    channel_ref: &str,
    message_id: i32,
    max_dimension: u32,
) -> Result<MediaDownload, Error> {
    let msg = msg.into();
    let media = msg.media.ok_or_else(|| Error::NoVisualMedia {
        media_type: "none".to_string(),
    })?;
    let media_type = convert_media_to_type(&media);

    // Preview requests use a photo variant or a server-side video thumbnail.
    let (thumbs, is_thumbnail) = match &media {
        Media::Photo(photo) => (photo.thumbs(), false),
        Media::Document(doc)
            if matches!(
                media_type,
                MediaType::Video | MediaType::Animation | MediaType::VideoNote
            ) =>
        {
            (doc.thumbs(), true)
        }
        _ => {
            return Err(Error::NoVisualMedia {
                media_type: format!("{:?}", media_type).to_lowercase(),
            });
        }
    };

    let candidates = size_candidates(&thumbs);
    let largest = candidates
        .iter()
        .max_by_key(|c| u64::from(c.width) * u64::from(c.height));
    let selected = select_size_candidate(&candidates, max_dimension).ok_or_else(|| {
        Error::DownloadFailed("no downloadable size variant available".to_string())
    })?;

    if selected.size_bytes > max_download_bytes {
        return Err(Error::MediaTooLarge {
            size_bytes: selected.size_bytes,
            max_bytes: max_download_bytes,
        });
    }

    let photo_size = thumbs
        .iter()
        .find(|t| t.photo_type() == selected.photo_type)
        .ok_or_else(|| Error::DownloadFailed("selected size variant disappeared".to_string()))?;

    // Construct the iterator on first poll so setup shares the transfer timeout.
    let chunks = futures::stream::try_unfold(None, |download| async move {
        let mut download = match download {
            Some(download) => download,
            None => client.iter_download(photo_size),
        };
        let next = download.next().await?;
        Ok::<_, grammers_client::InvocationError>(next.map(|chunk| (chunk, Some(download))))
    }).map_err(|error| {
        tracing::error!(channel_ref = %channel_ref, message_id, error = %error, "Media download failed");
        Error::DownloadFailed(format!("download failed: {error}"))
    });
    let bytes = collect_download(
        chunks,
        DownloadBounds {
            max_bytes: max_download_bytes,
            timeout_secs: download_secs,
        },
    )
    .await?;

    let caption = msg.caption;

    tracing::info!(
        channel_ref = %channel_ref,
        message_id,
        media_type = ?media_type,
        is_thumbnail,
        selected_type = %selected.photo_type,
        bytes = bytes.len(),
        "Media downloaded"
    );

    Ok(MediaDownload {
        lease: None,
        channel_id: crate::telegram::types::ChannelId::new(
            msg.peer_id.bare_id().ok_or(Error::UnsupportedPeer)?,
        )?,
        peer_namespace: match msg.peer_id.kind() {
            grammers_session::types::PeerKind::User => return Err(Error::UnsupportedPeer),
            grammers_session::types::PeerKind::Chat => crate::telegram::types::PeerNamespace::Chat,
            grammers_session::types::PeerKind::Channel => {
                crate::telegram::types::PeerNamespace::Channel
            }
        },
        bytes,
        media_type,
        is_thumbnail,
        caption,
        width: Some(selected.width),
        height: Some(selected.height),
        source_size_bytes: selected.size_bytes,
        video_info: extract_video_info(&media),
        largest_width: largest.map(|c| c.width),
        largest_height: largest.map(|c| c.height),
    })
}

#[derive(Clone, Copy)]
struct DownloadBounds {
    max_bytes: u64,
    timeout_secs: u64,
}

/// Transfer policy stays above the network iterator so real decisions are testable.
async fn collect_download<S>(chunks: S, bounds: DownloadBounds) -> Result<Vec<u8>, Error>
where
    S: Stream<Item = Result<Vec<u8>, Error>>,
{
    with_timeout(
        "download_media",
        bounds.timeout_secs,
        collect_chunks(chunks, bounds.max_bytes),
    )
    .await
}

async fn collect_chunks<S>(chunks: S, max_bytes: u64) -> Result<Vec<u8>, Error>
where
    S: Stream<Item = Result<Vec<u8>, Error>>,
{
    futures::pin_mut!(chunks);
    let mut data = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        let observed = data.len().saturating_add(chunk.len()) as u64;
        if observed > max_bytes {
            return Err(Error::MediaTooLarge {
                size_bytes: observed,
                max_bytes,
            });
        }
        data.try_reserve_exact(chunk.len())
            .map_err(|_| Error::DownloadFailed("raw media allocation failed".into()))?;
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

#[cfg(test)]
#[path = "tests/media_pipeline_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/media_download_fixtures.rs"]
mod media_fixtures;
