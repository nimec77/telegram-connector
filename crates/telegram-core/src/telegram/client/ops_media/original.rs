//! Select and transfer a complete Telegram attachment under its original deadline.
use super::collect_chunks;
use crate::error::Error;
use crate::telegram::converters::{convert_media_to_type, size_candidate};
use crate::telegram::media_pipeline::{self, MediaDeadline};
use crate::telegram::types::{ChannelId, MediaType, OriginalMediaFile, PeerNamespace};
use grammers_client::media::{Document, Downloadable, Media, PhotoSize};
use grammers_client::{Client, tl};
use grammers_session::types::{PeerId, PeerKind};

struct Attachment {
    content: FileContent,
    declared_size: u64,
    media_type: MediaType,
    mime_type: String,
    file_name: Option<String>,
}

enum FileContent {
    Embedded(Vec<u8>),
    Remote(RemoteFile),
}

struct RemoteFile {
    location: tl::enums::InputFileLocation,
    dc_id: Option<i32>,
}

// grammers stops at the reported size when given a size hint. Only a short
// network chunk (actual EOF) can establish that the whole original was read.
impl Downloadable for RemoteFile {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.location.clone())
    }

    fn dc_id(&self) -> Option<i32> {
        self.dc_id
    }
}

fn select_attachment(media: Media) -> Result<Attachment, Error> {
    let media_type = convert_media_to_type(&media);
    match media {
        Media::Document(doc) => document_attachment(doc, media_type),
        Media::Sticker(sticker) => document_attachment(sticker.document, media_type),
        Media::Photo(photo) => {
            let (size, selected) = photo
                .thumbs()
                .into_iter()
                .filter_map(|thumb| size_candidate(&thumb).map(|size| (size, thumb)))
                .max_by_key(|(size, _)| {
                    (
                        u64::from(size.width) * u64::from(size.height),
                        size.size_bytes,
                    )
                })
                .ok_or(Error::NoDownloadableMedia)?;
            let content = match selected {
                PhotoSize::Cached(cached) => FileContent::Embedded(cached.bytes),
                remote => FileContent::Remote(RemoteFile {
                    location: remote
                        .to_raw_input_location()
                        .ok_or(Error::NoDownloadableMedia)?,
                    dc_id: photo.dc_id(),
                }),
            };
            Ok(Attachment {
                content,
                declared_size: size.size_bytes,
                media_type,
                mime_type: "image/jpeg".into(),
                file_name: None,
            })
        }
        _ => Err(Error::NoDownloadableMedia),
    }
}

fn document_attachment(doc: Document, media_type: MediaType) -> Result<Attachment, Error> {
    let Some(tl::enums::Document::Document(raw)) = doc.raw.document.as_ref() else {
        return Err(Error::NoDownloadableMedia);
    };
    Ok(Attachment {
        content: FileContent::Remote(RemoteFile {
            location: doc
                .to_raw_input_location()
                .ok_or(Error::NoDownloadableMedia)?,
            dc_id: Some(raw.dc_id),
        }),
        declared_size: u64::try_from(raw.size).unwrap_or(0),
        mime_type: safe_mime_type(&raw.mime_type),
        file_name: doc.name().and_then(safe_file_name),
        media_type,
    })
}

// Restrict remote metadata to registered media-type name characters (RFC 6838).
fn safe_mime_type(value: &str) -> String {
    fn valid_name(name: &str) -> bool {
        name.len() <= 127
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    }
    if value.len() > 1024 || value.chars().any(char::is_control) {
        return "application/octet-stream".into();
    }
    let essence = value.split_once(';').map_or(value, |(mime, _)| mime).trim();
    match essence.split_once('/') {
        Some((kind, subtype)) if valid_name(kind) && valid_name(subtype) => {
            essence.to_ascii_lowercase()
        }
        _ => "application/octet-stream".into(),
    }
}

fn safe_file_name(value: &str) -> Option<String> {
    let basename = value.rsplit(['/', '\\']).next()?.trim();
    if basename.is_empty()
        || basename.len() > 255
        || basename.chars().all(|c| c == '.')
        || !basename
            .chars()
            .all(|c| c.is_alphanumeric() || " ._-()[]&+,#!'".contains(c))
    {
        return None;
    }
    Some(basename.to_owned())
}

pub(super) async fn download_attachment(
    client: &Client,
    peer: PeerId,
    media: Option<Media>,
    max_bytes: u64,
    deadline: MediaDeadline,
) -> Result<OriginalMediaFile, Error> {
    let peer_namespace = match peer.kind() {
        PeerKind::User => return Err(Error::UnsupportedPeer),
        PeerKind::Chat => PeerNamespace::Chat,
        PeerKind::Channel => PeerNamespace::Channel,
    };
    let channel_id = ChannelId::new(peer.bare_id().ok_or(Error::UnsupportedPeer)?)?;
    let lease = media_pipeline::acquire_raw(max_bytes, deadline).await?;
    deadline
        .run(async {
            let file = select_attachment(media.ok_or(Error::NoDownloadableMedia)?)?;
            if file.declared_size > max_bytes {
                return Err(Error::MediaTooLarge {
                    size_bytes: file.declared_size,
                    max_bytes,
                });
            }
            let bytes = match file.content {
                FileContent::Embedded(bytes) => bytes,
                FileContent::Remote(file) => {
                    let download = client.iter_download(&file);
                    let chunks = futures::stream::try_unfold(download, |mut iter| async move {
                        let next = iter
                            .next()
                            .await
                            .map_err(|_| Error::DownloadFailed("file transfer failed".into()))?;
                        Ok(next.map(|chunk| (chunk, iter)))
                    });
                    collect_chunks(chunks, max_bytes).await?
                }
            };
            if bytes.capacity() as u64 > max_bytes {
                return Err(Error::MediaTooLarge {
                    size_bytes: bytes.capacity() as u64,
                    max_bytes,
                });
            }
            if (bytes.len() as u64) < file.declared_size {
                return Err(Error::DownloadFailed(
                    "file transfer ended before the reported size".into(),
                ));
            }
            lease.record_retained(bytes.capacity());
            Ok(OriginalMediaFile {
                channel_id,
                peer_namespace,
                bytes,
                media_type: file.media_type,
                mime_type: file.mime_type,
                file_name: file.file_name,
                lease: Some(lease),
            })
        })
        .await?
}

#[cfg(test)]
#[path = "../tests/original_selection_tests.rs"]
mod tests;
