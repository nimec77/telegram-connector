//! An actual grammers client whose runner is retained but never polled: no I/O.
use super::{AccountStatus, Arc, Client, SqliteSession, TelegramClient, TimeoutConfig};
#[cfg(feature = "image-preview")]
use crate::error::Error;
#[cfg(feature = "image-preview")]
use grammers_client::tl;
use grammers_mtsender::SenderPool;
#[cfg(test)]
type WireStep = (Vec<u8>, Result<Vec<u8>, grammers_client::InvocationError>);

#[cfg(test)]
#[derive(Default)]
pub(crate) struct WireScript(std::sync::Mutex<std::collections::VecDeque<WireStep>>);

#[cfg(test)]
impl WireScript {
    pub(crate) fn expect(
        &self,
        body: Vec<u8>,
        reply: Result<Vec<u8>, grammers_client::InvocationError>,
    ) {
        self.0.lock().unwrap().push_back((body, reply));
    }
    pub(crate) fn reply(&self, body: Vec<u8>) -> Result<Vec<u8>, grammers_client::InvocationError> {
        let (expected, reply) = self.0.lock().unwrap().pop_front().expect("unexpected RPC");
        assert_eq!(body, expected);
        reply
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}
#[cfg(feature = "image-preview")]
use grammers_session::types::PeerId;

pub async fn stalled_client() -> (TelegramClient, impl Send, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.db");
    let session = Arc::new(SqliteSession::open(&path).await.expect("temporary session"));
    let pool = SenderPool::new(Arc::clone(&session), 1);
    let send_adapter = super::send_transport::FinalSendAdapter::new(pool.handle.thin.clone());
    let runner_handle = tokio::spawn(async {});
    let client = TelegramClient {
        api_id: 1,
        client: Client::new(pool.handle),
        send_adapter,
        session,
        session_path: path,
        timeouts: TimeoutConfig {
            send_secs: 30,
            upload_send_secs: 120,
            resolve_secs: 2,
            history_secs: 5,
            search_secs: 5,
            download_secs: 5,
        },
        max_download_bytes: 1024,
        search_deadline_secs: 20,
        account_status: tokio::sync::RwLock::new(AccountStatus::default()),
        runner_abort: runner_handle.abort_handle(),
        runner_handle: tokio::sync::Mutex::new(runner_handle),
        #[cfg(feature = "image-preview")]
        media_source: None,
        #[cfg(feature = "image-preview")]
        avatar_source: None,
        metadata_fixture: None,
        personal_send_fixture: None,
        stream_updates: None,
    };
    (client, pool.runner, dir)
}

#[cfg(feature = "image-preview")]
impl TelegramClient {
    /// Supply joined membership and raw media at the Telegram boundary for offline fixtures.
    pub fn set_media_source(&mut self, source: Arc<dyn crate::operations::JoinedMediaSource>) {
        self.media_source = Some(source);
    }

    /// Substitute Telegram responses while retaining profile validation and JPEG processing.
    pub fn set_avatar_source(&mut self, source: Arc<dyn AvatarSource>) {
        self.avatar_source = Some(source);
    }
}

/// Offline Telegram boundary for hosted author photo tests.
#[cfg(feature = "image-preview")]
#[async_trait::async_trait]
pub trait AvatarSource: Send + Sync {
    /// Return a raw users.getUsers response for this message context.
    ///
    /// # Errors
    /// Return the simulated Telegram failure.
    async fn users(
        &self,
        group: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Vec<tl::enums::User>, Error>;

    /// Return the raw small profile image.
    ///
    /// # Errors
    /// Return the simulated Telegram failure.
    async fn small_photo(&self, user_id: i64, photo_id: i64) -> Result<Vec<u8>, Error>;
}

/// Synthetic full Telegram user with a visible small photo.
#[cfg(feature = "image-preview")]
pub fn avatar_user(user_id: i64, photo_id: i64, bot: bool) -> tl::enums::User {
    let mut user = crate::test_helpers::raw_tl_user(user_id, Some("Author"), None, None);
    user.bot = bot;
    user.bot_info_version = bot.then_some(1);
    user.access_hash = Some(1234567);
    user.photo = Some(
        tl::types::UserProfilePhoto {
            has_video: false,
            personal: false,
            photo_id,
            stripped_thumb: None,
            dc_id: 2,
        }
        .into(),
    );
    user.into()
}

/// A small, valid JPEG that fits the stalled client's download budget.
#[cfg(feature = "image-preview")]
pub fn avatar_jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(32, 32))
        .expect("synthetic profile JPEG");
    bytes
}

#[path = "personal_send_fixture.rs"]
mod personal_send_fixture;
pub use personal_send_fixture::PersonalSendFixture;
