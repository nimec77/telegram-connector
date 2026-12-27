//! Client construction, accessors, and connection/account status.
//!
//! Unit of `client` (LM-2).

use super::TelegramClient;
use super::reader_session::{self, Mode};
use crate::config::{SearchConfig, TelegramConfig};
use crate::error::Error;
use crate::telegram::session_storage;
use crate::telegram::timeout::with_timeout;
use crate::telegram::types::AccountStatus;
use grammers_client::{Client, tl};
use grammers_session::storages::SqliteSession;
use std::path::Path;
use std::sync::Arc;

impl TelegramClient {
    /// Create a new Telegram client
    ///
    /// This handles both first-time setup (no session) and returning users (with session).
    /// If session exists, it will be loaded and used. Otherwise, a new session is created.
    ///
    /// After creation, call [`crate::TelegramClientTrait::refresh_account_status`]
    /// to determine if authentication is needed. Creates parent directories, opens
    /// or migrates the SQLite session, and spawns the sender-pool runner. Config
    /// values other than the raw-media cap are copied without validation; use the configuration validators.
    /// Construction itself has no aggregate timeout or account limiter charge.
    ///
    /// # Errors
    /// Returns [`Error::Auth`] for session directory/open/migration failures.
    /// Does not prompt or perform interactive login.
    pub async fn new(config: &TelegramConfig, search: &SearchConfig) -> Result<Self, Error> {
        Self::open(config, search, Mode::Standard).await
    }

    /// Open a client whose single native update receiver is available for account streams.
    ///
    /// Finish authentication before starting an account reader. The sender is shared
    /// by reads, writes, and the update reader.
    ///
    /// # Errors
    /// Returns the same configuration and storage errors as [Self::new].
    pub async fn new_with_streams(
        config: &TelegramConfig,
        search: &SearchConfig,
    ) -> Result<Self, Error> {
        Self::open(config, search, Mode::Streams).await
    }

    #[cfg(feature = "recording-keepalive")]
    /// Open a streaming client with a keepalive control for its home connection.
    ///
    /// As with [Self::new_with_streams], the reader owns the channel checkpoints.
    /// Pass a fresh control per account and retain a clone to apply later recording changes.
    /// A new control keeps the default interval until the account starts recording.
    ///
    /// # Errors
    /// Returns the same configuration and storage errors as [Self::new].
    pub async fn new_with_recording_control(
        config: &TelegramConfig,
        search: &SearchConfig,
        control: super::HomeKeepalive,
    ) -> Result<Self, Error> {
        Self::open(config, search, Mode::Recording(control)).await
    }

    /// Reopen a retired generation without SDK retries or automatic sign-in.
    /// The caller owns the exclusive generation lease, logout RPC deadline and retry schedule.
    ///
    /// # Errors
    /// Rejects a missing session and returns the usual [Self::new] storage or configuration errors.
    pub async fn new_for_logout(config: &TelegramConfig) -> Result<Self, Error> {
        if !config.session_file.is_file() {
            return Err(Error::Auth("Missing retirement session".into()));
        }
        Self::open(
            config,
            &crate::config::defaults::default_search_config(),
            Mode::Logout,
        )
        .await
    }

    pub(super) async fn new_for_login(config: &TelegramConfig) -> Result<Self, Error> {
        Self::open(
            config,
            &crate::config::defaults::default_search_config(),
            Mode::Login,
        )
        .await
    }

    async fn open(
        config: &TelegramConfig,
        search: &SearchConfig,
        mode: Mode,
    ) -> Result<Self, Error> {
        config.validate_media_limits().map_err(|_| {
            Error::InvalidInput(
                "telegram.max_download_bytes must fit the 80 MiB raw-memory allowance".into(),
            )
        })?;
        tracing::debug!("Opening private session storage");
        let session = if matches!(mode, Mode::Login) {
            session_storage::open_login_session(&config.session_file).await?
        } else {
            session_storage::open_private_session(&config.session_file).await?
        };

        // Create sender pool
        tracing::info!("Creating sender pool...");
        let stream_enabled = !matches!(mode, Mode::Standard);
        let pool = reader_session::sender_pool(Arc::clone(&session), config.api_id, mode);
        let send_adapter = super::send_transport::FinalSendAdapter::new(pool.handle.thin.clone());

        // Create client before spawning runner (Client::new takes SenderPoolFatHandle)
        let client = Client::new(pool.handle);

        let stream_updates =
            stream_enabled.then(|| std::sync::Mutex::new(Some(pool.updates.into())));

        // Spawn the runner in the background
        let runner_handle = tokio::spawn(async move {
            pool.runner.run().await;
        });

        tracing::info!("Telegram client created successfully");

        Ok(Self {
            api_id: config.api_id,
            client,
            send_adapter,
            session,
            session_path: config.session_file.clone(),
            timeouts: config.timeouts.clone(),
            max_download_bytes: config.max_download_bytes,
            search_deadline_secs: search.deadline_seconds,
            account_status: tokio::sync::RwLock::new(AccountStatus::default()),
            runner_abort: runner_handle.abort_handle(),
            runner_handle: tokio::sync::Mutex::new(runner_handle),
            #[cfg(all(feature = "image-preview", any(test, feature = "test-support")))]
            media_source: None,
            #[cfg(all(feature = "image-preview", any(test, feature = "test-support")))]
            avatar_source: None,
            #[cfg(any(test, feature = "test-support"))]
            metadata_fixture: None,
            #[cfg(any(test, feature = "test-support"))]
            personal_send_fixture: None,
            stream_updates,
        })
    }

    /// Stop the sender and await its exit before opening a replacement session client.
    ///
    /// Requests on every SDK clone sharing this sender end. Host-managed stream
    /// readers should be closed before the sender.
    pub async fn close(&self) {
        self.client.disconnect();
        let mut handle = self.runner_handle.lock().await;
        if !handle.is_finished() {
            let grace = std::time::Duration::from_secs(self.timeouts.resolve_secs);
            if tokio::time::timeout(grace, &mut *handle).await.is_err() {
                handle.abort();
                let _ = (&mut *handle).await;
            }
        }
    }

    /// Abort the sender immediately, including when a host retains account leases.
    pub fn abort_sender(&self) {
        self.client.disconnect();
        self.runner_abort.abort();
    }

    /// Borrow the upstream grammers client for compatibility/integration.
    /// Calls made through it bypass this crate's validation, charging, redaction
    /// and timeout wrappers; the embedder owns those policies.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Borrow the upstream SQLite session. Mutating it directly bypasses the
    /// connector's lifecycle policy; this signature tracks pinned grammers.
    pub fn session(&self) -> &SqliteSession {
        &self.session
    }

    /// Get the session file path
    pub fn session_path(&self) -> &Path {
        &self.session_path
    }

    pub(super) async fn refresh_account_status_impl(&self) -> Result<AccountStatus, Error> {
        refresh_account_status_with(
            &self.account_status,
            self.timeouts.resolve_secs,
            async {
                self.client
                    .is_authorized()
                    .await
                    .map_err(|e| Error::TelegramApi(format!("Authorization check failed: {e}")))
            },
            async {
                let me = self
                    .client
                    .get_me()
                    .await
                    .map_err(|e| Error::TelegramApi(format!("Account lookup failed: {e}")))?;
                match &me.raw {
                    tl::enums::User::User(user) => Ok(user.premium),
                    tl::enums::User::Empty(_) => {
                        Err(Error::TelegramApi("Account lookup returned no user".into()))
                    }
                }
            },
        )
        .await
    }
}

impl Drop for TelegramClient {
    fn drop(&mut self) {
        if self.stream_updates.is_some() {
            self.runner_abort.abort();
        }
    }
}

// The transport seam stays below TelegramClientTrait so timeout/cache policy is
// exercised without replacing the production client with a whole-client mock.
async fn refresh_account_status_with(
    cache: &tokio::sync::RwLock<AccountStatus>,
    timeout_secs: u64,
    authorization: impl std::future::Future<Output = Result<bool, Error>>,
    premium: impl std::future::Future<Output = Result<bool, Error>>,
) -> Result<AccountStatus, Error> {
    let authorized = with_timeout("account_authorization", timeout_secs, authorization).await?;
    {
        let mut status = cache.write().await;
        status.authorized = authorized;
        status.authorization_checked_at = Some(crate::UtcTimestamp::now());
        if !authorized {
            status.premium = None;
            status.premium_checked_at = None;
        }
    }
    if authorized {
        match with_timeout("account_premium", timeout_secs, premium).await {
            Ok(premium) => {
                let mut status = cache.write().await;
                // Do not restore account data after a concurrent successful logout observation.
                if status.authorized {
                    status.premium = Some(premium);
                    status.premium_checked_at = Some(crate::UtcTimestamp::now());
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Premium refresh failed; keeping last successful observation");
            }
        }
    }
    Ok(*cache.read().await)
}

#[cfg(test)]
#[path = "tests/lifecycle_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "tests/session_permissions.rs"]
mod permission_tests;
