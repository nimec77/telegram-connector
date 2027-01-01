//! One browser login on a fresh, private Telegram generation.

use super::TelegramClient;
use crate::config::{RateLimitConfig, TelegramConfig};
use crate::error::Error;
use crate::rate_limiter::{RateLimiter, RateLimiterTrait as _};
use crate::streams::UpdateInbox;
use crate::telegram::timeout::with_timeout;
use grammers_client::client::PasswordToken;
use grammers_client::{InvocationError, SignInError, tl};
use grammers_session::Session as _;
use grammers_session::types::{PeerAuth, PeerInfo};
use grammers_session::updates::UpdatesLike;

/// A single-use client for hosted login. The caller owns start admission, absolute expiry
/// and durable verification intent. This client charges one local token per Telegram operation,
/// including migration and password-information requests, within each step's resolve timeout.
/// Dropping it stops the temporary sender without deleting the session needed for remote logout.
pub struct DirectLogin {
    client: TelegramClient,
    flow: Flow,
}

/// Next browser action. The QR token is a private, transient credential.
pub enum LoginStep {
    /// Show a locally rendered QR code until the given Unix time.
    Qr {
        /// Raw Telegram token, before base64url encoding.
        token: Vec<u8>,
        /// Expiry in Unix seconds.
        expires: i64,
    },
    /// Await the code requested by this client.
    Code,
    /// Await Telegram two-step verification.
    Password,
    /// Ready for a fresh self lookup via [DirectLogin::account_id].
    Authorized,
}

enum Input<'a> {
    StartQr(&'a str),
    PollQr(&'a str),
    Phone(&'a str, &'a str),
    Code(&'a str),
    Password(&'a str),
}

impl DirectLogin {
    /// Open a new, unshared session with a dedicated bounded update receiver.
    ///
    /// # Errors
    /// Returns a configuration or private storage failure.
    pub async fn open(config: &TelegramConfig, rates: &RateLimitConfig) -> Result<Self, Error> {
        rates
            .validate()
            .map_err(|_| Error::InvalidInput("Invalid login rate configuration".into()))?;
        let client = TelegramClient::new_for_login(config).await?;
        let updates = client.take_stream_updates().map_err(|_| unavailable())?;
        Ok(Self {
            client,
            flow: Flow::new(config.api_id, updates, rates),
        })
    }

    /// Request the first Telegram login token within the configured resolve budget.
    ///
    /// # Errors
    /// Returns a redacted login, flood, timeout or connectivity error.
    pub async fn start_qr(&mut self, api_hash: &str) -> Result<LoginStep, Error> {
        self.advance(Input::StartQr(api_hash)).await
    }

    /// Consume a login update or refresh an expired token. Does not wait for user input.
    ///
    /// # Errors
    /// Returns a redacted login, flood, timeout or connectivity error.
    pub async fn poll_qr(&mut self, api_hash: &str) -> Result<LoginStep, Error> {
        self.advance(Input::PollQr(api_hash)).await
    }

    /// Request a code once for the supplied phone number.
    ///
    /// # Errors
    /// Returns a redacted login, flood, timeout or connectivity error.
    pub async fn start_phone(&mut self, phone: &str, api_hash: &str) -> Result<LoginStep, Error> {
        self.advance(Input::Phone(phone, api_hash)).await
    }

    /// Consume the phone challenge, possibly advancing to two-step verification.
    ///
    /// # Errors
    /// Returns a redacted login, flood, timeout or connectivity error.
    pub async fn code(&mut self, code: &str) -> Result<LoginStep, Error> {
        self.advance(Input::Code(code)).await
    }

    /// Complete the current two-step challenge through the pinned SDK.
    ///
    /// # Errors
    /// Returns a redacted login, flood, timeout or connectivity error.
    pub async fn password(&mut self, password: &str) -> Result<LoginStep, Error> {
        self.advance(Input::Password(password)).await
    }

    async fn advance(&mut self, input: Input<'_>) -> Result<LoginStep, Error> {
        with_timeout(
            "telegram_login",
            self.client.timeouts.resolve_secs,
            self.flow
                .advance(&self.client, input, jiff::Timestamp::now().as_second()),
        )
        .await
    }

    /// Verify the current personal self against the completed login and cache it for reuse.
    ///
    /// # Errors
    /// Rejects invalid or inconsistent users, upstream failures, flood waits and timeouts.
    pub async fn account_id(&self) -> Result<i64, Error> {
        with_timeout("verify_login", self.client.timeouts.resolve_secs, async {
            let user = self.flow.identity(&self.client).await?;
            self.client
                .session
                .cache_peer(PeerInfo::User {
                    id: user.id,
                    auth: user.access_hash.map(PeerAuth::from_hash),
                    is_self: Some(true),
                    bot: Some(false),
                })
                .await
                .map_err(|_| unavailable())?;
            Ok(user.id)
        })
        .await
    }

    /// Stop and join the temporary sender before opening a new owner or logout client.
    pub async fn close(&self) {
        self.client.close().await;
    }
}

impl TelegramClient {
    /// Resolve the currently authorized personal user within the resolve deadline.
    /// The caller owns account admission.
    ///
    /// # Errors
    /// Rejects missing, incomplete, deleted, bot or foreign self records and RPC failures.
    pub async fn personal_account_id(&self) -> Result<i64, Error> {
        with_timeout("personal_account_id", self.timeouts.resolve_secs, async {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(id) = self
                .metadata_fixture
                .as_ref()
                .and_then(|f| f.personal_id.as_ref())
            {
                return Ok(id.load(std::sync::atomic::Ordering::SeqCst));
            }
            let users = self.read_once(&self_query()).await;
            Ok(validate_self(users)?.id)
        })
        .await
    }
}

trait LoginRpc {
    async fn request<R: tl::RemoteCall + tl::Identifiable>(
        &self,
        request: &R,
    ) -> Result<R::Return, InvocationError>;
    async fn migrate(&self, dc: i32) -> Result<(), Error>;
    async fn check(&self, token: PasswordToken, password: &str) -> Result<tl::enums::User, Error>;
}

impl LoginRpc for TelegramClient {
    async fn request<R: tl::RemoteCall + tl::Identifiable>(
        &self,
        request: &R,
    ) -> Result<R::Return, InvocationError> {
        self.client.invoke(request).await
    }

    async fn migrate(&self, dc: i32) -> Result<(), Error> {
        if dc <= 0
            || self
                .session
                .dc_option(dc)
                .map_err(|_| unavailable())?
                .is_none()
        {
            return Err(unavailable());
        }
        // A restart must target the new home even if import succeeds but its reply is lost.
        self.session
            .set_home_dc_id(dc)
            .await
            .map_err(|_| unavailable())
    }

    async fn check(&self, token: PasswordToken, password: &str) -> Result<tl::enums::User, Error> {
        self.client
            .check_password(token, password.as_bytes())
            .await
            .map(|user| user.raw)
            .map_err(|error| match error {
                SignInError::Other(error) => rpc_error(error),
                _ => denied(),
            })
    }
}

fn denied() -> Error {
    Error::Auth("Telegram login was not completed".into())
}

fn unavailable() -> Error {
    Error::TelegramApi("Telegram login unavailable".into())
}

fn rpc_error(error: InvocationError) -> Error {
    match error {
        InvocationError::Rpc(rpc) if rpc.code == 420 => Error::RateLimit {
            retry_after_seconds: u64::from(rpc.value.unwrap_or(1).max(1)),
            detail: String::new(),
        },
        InvocationError::Rpc(rpc) if (400..500).contains(&rpc.code) => denied(),
        _ => unavailable(),
    }
}

enum State {
    New,
    Qr { token: Vec<u8>, expires: i64 },
    Code { phone: String, hash: String },
    Password(PasswordToken),
    Authorized(i64),
    Ended,
}

struct Flow {
    limiter: RateLimiter,
    api_id: i32,
    updates: UpdateInbox,
    state: State,
}

impl Flow {
    fn new(api_id: i32, updates: UpdateInbox, rates: &RateLimitConfig) -> Self {
        Self {
            limiter: RateLimiter::new(rates),
            api_id,
            updates,
            state: State::New,
        }
    }

    async fn advance(
        &mut self,
        rpc: &impl LoginRpc,
        input: Input<'_>,
        now: i64,
    ) -> Result<LoginStep, Error> {
        // Consume the old challenge *before* awaiting a network operation. A cancelled
        // request may have reached Telegram. Never repeat it on the same generation.
        let prior = std::mem::replace(&mut self.state, State::Ended);
        let next = match (prior, input) {
            (State::New, Input::StartQr(hash)) => self.export(rpc, hash, now).await?,
            (State::Qr { token, expires }, Input::PollQr(hash)) => {
                if now >= expires || login_update(&mut self.updates)? {
                    self.export(rpc, hash, now).await?
                } else {
                    State::Qr { token, expires }
                }
            }
            (State::New, Input::Phone(phone, hash)) => self.send_code(rpc, phone, hash).await?,
            (State::Code { phone, hash }, Input::Code(code)) => {
                self.charge().await?;
                let result = rpc
                    .request(&tl::functions::auth::SignIn {
                        phone_number: phone,
                        phone_code_hash: hash,
                        phone_code: Some(code.to_owned()),
                        email_verification: None,
                    })
                    .await;
                match result {
                    Ok(auth) => authorized(auth)?,
                    Err(error) => self.password_or_error(rpc, error).await?,
                }
            }
            (State::Password(token), Input::Password(password)) => {
                self.charge().await?;
                let user = rpc.check(token, password).await?;
                State::Authorized(personal(user)?.id)
            }
            (state, _) => {
                self.state = state;
                return Err(denied());
            }
        };
        let step = match &next {
            State::Qr { token, expires } => LoginStep::Qr {
                token: token.clone(),
                expires: *expires,
            },
            State::Code { .. } => LoginStep::Code,
            State::Password(_) => LoginStep::Password,
            State::Authorized(_) => LoginStep::Authorized,
            State::New | State::Ended => return Err(denied()),
        };
        self.state = next;
        Ok(step)
    }

    async fn identity(&self, rpc: &impl LoginRpc) -> Result<tl::types::User, Error> {
        let State::Authorized(expected) = self.state else {
            return Err(denied());
        };
        self.charge().await?;
        let user = current_self(rpc).await?;
        if expected != user.id {
            return Err(denied());
        }
        Ok(user)
    }
}

fn login_update(inbox: &mut UpdateInbox) -> Result<bool, Error> {
    use tl::enums::{Update, Updates};
    use tokio::sync::mpsc::error::TryRecvError;
    // Poll only this login's bounded sender queue. Do not follow a flood of unrelated updates.
    for _ in 0..100 {
        let received = match inbox {
            UpdateInbox::Standard(rx) => rx.try_recv(),
            UpdateInbox::Timed(rx) => rx.try_recv().map(|(update, _)| update),
        };
        let updates = match received {
            Ok(UpdatesLike::Updates(updates)) => updates,
            Ok(_) => continue,
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => return Err(unavailable()),
        };
        let items = match &updates {
            Updates::UpdateShort(short) => std::slice::from_ref(&short.update),
            Updates::Updates(full) => &full.updates,
            Updates::Combined(full) => &full.updates,
            _ => continue,
        };
        if items.iter().any(|u| matches!(u, Update::LoginToken)) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Flow {
    // The caller bounds this single local wait and the whole RPC sequence with the same
    // resolve timeout. A Telegram flood wait is propagated without replaying a request.
    async fn charge(&self) -> Result<(), Error> {
        match self.limiter.acquire(1).await {
            Err(Error::RateLimit {
                retry_after_seconds,
                ..
            }) => {
                tokio::time::sleep(std::time::Duration::from_secs(retry_after_seconds)).await;
                self.limiter.acquire(1).await
            }
            result => result,
        }
    }

    async fn export(&self, rpc: &impl LoginRpc, hash: &str, now: i64) -> Result<State, Error> {
        use tl::enums::auth::LoginToken;
        self.charge().await?;
        let token = rpc
            .request(&tl::functions::auth::ExportLoginToken {
                api_id: self.api_id,
                api_hash: hash.to_owned(),
                except_ids: Vec::new(),
            })
            .await;
        let confirmed = match token {
            Ok(LoginToken::Token(qr)) => {
                if i64::from(qr.expires) <= now || qr.token.is_empty() {
                    return Err(denied());
                }
                return Ok(State::Qr {
                    token: qr.token,
                    expires: i64::from(qr.expires),
                });
            }
            Ok(LoginToken::MigrateTo(migration)) => {
                rpc.migrate(migration.dc_id).await?;
                self.charge().await?;
                rpc.request(&tl::functions::auth::ImportLoginToken {
                    token: migration.token,
                })
                .await
            }
            result => result,
        };
        match confirmed {
            Ok(LoginToken::Success(success)) => authorized(success.authorization),
            Ok(_) => Err(denied()),
            Err(error) => self.password_or_error(rpc, error).await,
        }
    }

    // Match the pinned client's request settings but keep unsupported responses fallible.
    // request_login_code() in this SDK panics on PaymentRequired and Success.
    async fn send_code(
        &self,
        rpc: &impl LoginRpc,
        phone: &str,
        hash: &str,
    ) -> Result<State, Error> {
        use tl::enums::auth::{SentCode, SentCodeType};
        let request = tl::functions::auth::SendCode {
            phone_number: phone.to_owned(),
            api_id: self.api_id,
            api_hash: hash.to_owned(),
            settings: tl::types::CodeSettings {
                allow_flashcall: false,
                current_number: false,
                allow_app_hash: false,
                allow_missed_call: false,
                allow_firebase: false,
                unknown_number: false,
                logout_tokens: None,
                token: None,
                app_sandbox: None,
            }
            .into(),
        };
        self.charge().await?;
        let response = match rpc.request(&request).await {
            Err(InvocationError::Rpc(error)) if error.code == 303 => {
                let dc = error
                    .value
                    .and_then(|id| i32::try_from(id).ok())
                    .ok_or_else(unavailable)?;
                rpc.migrate(dc).await?;
                self.charge().await?;
                rpc.request(&request).await
            }
            result => result,
        };
        match response {
            Ok(SentCode::Code(code))
                if matches!(
                    code.r#type,
                    SentCodeType::App(_) | SentCodeType::Sms(_) | SentCodeType::Call(_)
                ) =>
            {
                Ok(State::Code {
                    phone: request.phone_number,
                    hash: code.phone_code_hash,
                })
            }
            Ok(SentCode::Success(success)) => authorized(success.authorization),
            Ok(_) => Err(denied()),
            Err(error) => self.password_or_error(rpc, error).await,
        }
    }

    async fn password_or_error(
        &self,
        rpc: &impl LoginRpc,
        error: InvocationError,
    ) -> Result<State, Error> {
        if !error.is("SESSION_PASSWORD_NEEDED") {
            return Err(rpc_error(error));
        }
        self.charge().await?;
        let password: tl::types::account::Password = rpc
            .request(&tl::functions::account::GetPassword {})
            .await
            .map_err(rpc_error)?
            .into();
        if !password.has_password
            || matches!(
                password.current_algo,
                None | Some(tl::enums::PasswordKdfAlgo::Unknown)
            )
            || password.srp_id.is_none()
            || password.srp_b.as_ref().is_none_or(Vec::is_empty)
        {
            return Err(denied());
        }
        Ok(State::Password(PasswordToken::new(password)))
    }
}

fn authorized(auth: tl::enums::auth::Authorization) -> Result<State, Error> {
    let tl::enums::auth::Authorization::Authorization(auth) = auth else {
        return Err(denied());
    };
    Ok(State::Authorized(personal(auth.user)?.id))
}

// This is the exact get_me() RPC. Inspect cardinality ourselves as the SDK panics
// on an empty or ambiguous response.
async fn current_self(rpc: &impl LoginRpc) -> Result<tl::types::User, Error> {
    validate_self(rpc.request(&self_query()).await)
}

fn self_query() -> tl::functions::users::GetUsers {
    tl::functions::users::GetUsers {
        id: vec![tl::enums::InputUser::UserSelf],
    }
}

fn validate_self(
    users: Result<Vec<tl::enums::User>, InvocationError>,
) -> Result<tl::types::User, Error> {
    let users = users.map_err(|error| match &error {
        // A retained session check can permanently end website access.
        // Unclassified errors give no evidence that Telegram revoked it.
        InvocationError::Rpc(rpc)
            if matches!(rpc.code, 401 | 420) || rpc.name == "AUTH_KEY_DUPLICATED" =>
        {
            rpc_error(error)
        }
        _ => unavailable(),
    })?;
    let [user] = users.try_into().map_err(|_| unavailable())?;
    personal(user)
}

fn personal(user: tl::enums::User) -> Result<tl::types::User, Error> {
    match user {
        tl::enums::User::User(me)
            if me.id > 0 && me.is_self && !me.min && !me.bot && !me.deleted =>
        {
            Ok(me)
        }
        _ => Err(denied()),
    }
}

#[cfg(test)]
#[path = "tests/qr_login.rs"]
mod tests;
