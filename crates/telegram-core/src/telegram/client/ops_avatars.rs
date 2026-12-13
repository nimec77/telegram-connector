//! One-shot profile reads scoped to an observed group message.

use super::TelegramClient;
use super::stream_source::stream_rpc_error;
use crate::error::Error;
use crate::operations::preview;
use crate::telegram::timeout::with_timeout;
use grammers_client::media::{Downloadable as _, Photo};
use grammers_client::tl::{self, Deserializable as _};
use grammers_session::Session as _;
use grammers_session::types::{ChannelKind, PeerId, PeerInfo, PeerKind, PeerRef};

const MAX_SOURCE_BYTES: u64 = 64 * 1024;
const MAX_STRIPPED_BYTES: usize = 4096;

/// Current Telegram photo identity with private, account-local download authority.
/// Keep it only for the duration of the authorized lookup.
pub struct AuthorPhoto {
    peer: tl::types::InputPeerUser,
    bot: bool,
    photo_id: i64,
    dc_id: i32,
    stripped_thumb: Option<Vec<u8>>,
}

impl AuthorPhoto {
    /// The photo ID to compare with the observed profile before using the photo.
    pub fn photo_id(&self) -> i64 {
        self.photo_id
    }

    /// Whether the confirmed sender is a bot.
    pub fn bot(&self) -> bool {
        self.bot
    }

    fn confirmed(users: &[tl::enums::User], user_id: i64) -> Option<Self> {
        let [tl::enums::User::User(user)] = users else {
            return None;
        };
        if user.id != user_id || user.min || user.deleted || user.restricted {
            return None;
        }
        let Some(tl::enums::UserProfilePhoto::Photo(photo)) = &user.photo else {
            return None;
        };
        if photo.personal || photo.photo_id == 0 || photo.dc_id <= 0 {
            return None;
        }
        Some(Self {
            peer: tl::types::InputPeerUser {
                user_id,
                access_hash: user.access_hash.filter(|hash| *hash != 0)?,
            },
            bot: user.bot,
            photo_id: photo.photo_id,
            dc_id: photo.dc_id,
            stripped_thumb: photo
                .stripped_thumb
                .as_ref()
                .filter(|bytes| bytes.len() <= MAX_STRIPPED_BYTES)
                .cloned(),
        })
    }

    fn stripped_jpeg(&self) -> Option<Vec<u8>> {
        let bytes = self.stripped_thumb.as_deref()?;
        let [1, height, width, scan @ ..] = bytes else {
            return None;
        };
        // The SDK supplies a baseline 4:2:0 JPEG header. Each 16x16 MCU
        // needs at least four bytes even for uniform pixels. Some decoders
        // silently fill truncated scans. Reject those and embedded markers.
        let blocks = usize::from(height.div_ceil(16)) * usize::from(width.div_ceil(16));
        if blocks == 0
            || scan.len() < 4 * blocks
            || scan.ends_with(&[0xff])
            || scan.windows(2).any(|pair| pair[0] == 0xff && pair[1] != 0)
        {
            return None;
        }
        // The public SDK expands the stripped format through Photo::thumbs.
        // This local wrapper carries no file reference or download authority.
        let size = tl::types::PhotoStrippedSize {
            r#type: "i".into(),
            bytes: bytes.to_vec(),
        };
        let photo = tl::types::Photo {
            has_stickers: false,
            id: self.photo_id,
            access_hash: 0,
            file_reference: Vec::new(),
            date: 0,
            sizes: vec![size.into()],
            video_sizes: None,
            dc_id: self.dc_id,
        };
        Photo::from_raw(photo.into()).thumbs().first()?.to_data()
    }

    fn small_photo_request(&self, limit: i32) -> tl::functions::upload::GetFile {
        tl::functions::upload::GetFile {
            precise: true,
            cdn_supported: false,
            location: tl::types::InputPeerPhotoFileLocation {
                big: false,
                peer: self.peer.clone().into(),
                photo_id: self.photo_id,
            }
            .into(),
            offset: 0,
            limit,
        }
    }
}

impl TelegramClient {
    /// Confirm the current non-personal photo of a recorded user or bot.
    /// The caller must check group access and charge one operation first.
    /// Missing session authority and inconclusive profiles yield no photo.
    ///
    /// # Errors
    /// Returns invalid input, session, Telegram or resolve timeout errors.
    pub async fn author_photo(
        &self,
        group: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Option<AuthorPhoto>, Error> {
        if group.kind() == PeerKind::User || message_id <= 0 || PeerId::user(user_id).is_none() {
            return Err(Error::InvalidInput("Invalid group author context".into()));
        }
        with_timeout("author_photo", self.timeouts.resolve_secs, async {
            let users = self.avatar_users(group, message_id, user_id).await?;
            Ok(AuthorPhoto::confirmed(&users, user_id))
        })
        .await
    }

    async fn avatar_users(
        &self,
        group: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Vec<tl::enums::User>, Error> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(source) = &self.avatar_source {
            return source.users(group, message_id, user_id).await;
        }

        let Some(request) = self.author_request(group, message_id, user_id).await? else {
            return Ok(Vec::new());
        };
        let dc = self.session.home_dc_id().map_err(|_| unavailable())?;
        self.avatar_rpc(dc, &request).await
    }

    async fn author_request(
        &self,
        group: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Option<tl::functions::users::GetUsers>, Error> {
        let peer = match group.kind() {
            PeerKind::Chat => group.to_ambient_ref(),
            PeerKind::Channel => {
                // Never fall back to iterating dialogs for a missing access hash.
                let Some(PeerInfo::Channel {
                    id,
                    auth: Some(auth),
                    kind: Some(ChannelKind::Megagroup | ChannelKind::Gigagroup),
                }) = self.session.peer(group).await.map_err(|_| unavailable())?
                else {
                    return Ok(None);
                };
                if group.bare_id() != Some(id) || auth.hash() == 0 {
                    return Ok(None);
                }
                PeerRef { id: group, auth }
            }
            PeerKind::User => return Err(Error::UnsupportedPeer),
        };
        let author = tl::types::InputUserFromMessage {
            peer: peer.into(),
            msg_id: message_id,
            user_id,
        };
        Ok(Some(tl::functions::users::GetUsers {
            id: vec![author.into()],
        }))
    }

    /// Fetch only the small profile image and emit a freshly encoded JPEG
    /// of at most 96 pixels per side and 32 KiB. Charge one operation first.
    /// For photos outside the account's home data center, only the inline
    /// thumbnail from the confirmed profile is eligible.
    ///
    /// # Errors
    /// Returns a Telegram, size, image processing or total download timeout
    /// error. Redirects and incomplete images fail without a second request.
    pub async fn download_author_avatar(&self, photo: &AuthorPhoto) -> Result<Vec<u8>, Error> {
        with_timeout(
            "download_author_avatar",
            self.timeouts.download_secs,
            async {
                // Telegram's precise upload.getFile requires 1 KiB granularity.
                let limit = self.max_download_bytes.min(MAX_SOURCE_BYTES) / 1024 * 1024;
                if limit == 0 {
                    return Err(Error::MediaTooLarge {
                        size_bytes: 1024,
                        max_bytes: self.max_download_bytes,
                    });
                }
                let bytes = self.avatar_bytes(photo, limit as i32).await?;
                if bytes.len() as u64 > limit {
                    return Err(Error::MediaTooLarge {
                        size_bytes: bytes.len() as u64,
                        max_bytes: limit,
                    });
                }
                preview::image_job(move || preview::author_avatar(&bytes)).await
            },
        )
        .await
    }

    async fn avatar_bytes(&self, photo: &AuthorPhoto, limit: i32) -> Result<Vec<u8>, Error> {
        let home = self.session.home_dc_id().map_err(|_| unavailable())?;
        // Opening another DC can block the shared sender, including capture,
        // even after our deadline drops the waiter. Never submit that request.
        if photo.dc_id != home {
            return photo.stripped_jpeg().ok_or_else(|| {
                Error::DownloadFailed("Inline author thumbnail unavailable".into())
            });
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(source) = &self.avatar_source {
            return source.small_photo(photo.peer.user_id, photo.photo_id).await;
        }

        let request = photo.small_photo_request(limit);
        let file = self.avatar_rpc(home, &request).await?;
        small_photo_bytes(file)
    }

    // The raw sender submits exactly once. SDK retry and CDN handling would
    // permit additional calls outside the caller's rate-limit admission.
    async fn avatar_rpc<R: tl::RemoteCall>(
        &self,
        dc: i32,
        request: &R,
    ) -> Result<R::Return, Error> {
        let body = self
            .send_adapter
            .submit(dc, request.to_bytes())
            .await
            .map_err(|error| match stream_rpc_error(error) {
                Error::TelegramApi(_) => unavailable(),
                typed => typed,
            })?;
        let mut cursor = tl::Cursor::from_slice(&body);
        let value = R::Return::deserialize(&mut cursor).map_err(|_| unavailable())?;
        if cursor.pos() != body.len() {
            return Err(unavailable());
        }
        Ok(value)
    }
}

fn small_photo_bytes(file: tl::enums::upload::File) -> Result<Vec<u8>, Error> {
    match file {
        tl::enums::upload::File::File(file)
            if file.r#type == tl::enums::storage::FileType::FileJpeg =>
        {
            Ok(file.bytes)
        }
        _ => Err(Error::DownloadFailed("Author thumbnail unavailable".into())),
    }
}

fn unavailable() -> Error {
    Error::TelegramApi("Author photo unavailable".into())
}

#[cfg(test)]
#[path = "tests/ops_avatars_tests.rs"]
mod tests;
