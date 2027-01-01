//! Script the TL boundary only. An unexpected call (including a send) fails the test.

use super::*;
use crate::test_helpers::raw_tl_user;
use grammers_client::tl::functions::account::GetPassword;
use grammers_client::tl::functions::auth::{ExportLoginToken, ImportLoginToken, SendCode, SignIn};
use grammers_client::tl::functions::users::GetUsers;
use grammers_client::tl::{Deserializable as _, Serializable as _};
use grammers_mtsender::RpcError;
use std::collections::VecDeque;
use std::sync::Mutex;
use tokio::sync::mpsc;

enum Step {
    Rpc(u32, Result<Vec<u8>, InvocationError>),
    Migrate(i32),
    Password,
}
struct Fake(Mutex<VecDeque<Step>>);

impl Fake {
    fn next(&self) -> Step {
        self.0
            .lock()
            .expect("script")
            .pop_front()
            .expect("unexpected Telegram request")
    }
}

impl LoginRpc for Fake {
    async fn request<R: tl::RemoteCall + tl::Identifiable>(
        &self,
        _: &R,
    ) -> Result<R::Return, InvocationError> {
        let Step::Rpc(id, result) = self.next() else {
            panic!("wrong request order")
        };
        assert_eq!(R::CONSTRUCTOR_ID, id);
        Ok(R::Return::from_bytes(&result?).expect("decode fixture"))
    }

    async fn migrate(&self, dc: i32) -> Result<(), Error> {
        assert!(matches!(self.next(), Step::Migrate(expected) if dc == expected));
        Ok(())
    }

    async fn check(&self, _: PasswordToken, password: &str) -> Result<tl::enums::User, Error> {
        assert!(matches!(self.next(), Step::Password));
        assert_eq!(password, "fixture password");
        Ok(personal().into())
    }
}

fn script(actions: impl IntoIterator<Item = Step>) -> (Fake, Flow, mpsc::Sender<UpdatesLike>) {
    let (tx, rx) = mpsc::channel(4);
    (
        Fake(Mutex::new(actions.into_iter().collect())),
        Flow::new(1, rx.into(), &RateLimitConfig::default()),
        tx,
    )
}

fn reply<R: tl::RemoteCall + tl::Identifiable>(data: R::Return) -> Step
where
    R::Return: tl::Serializable,
{
    Step::Rpc(R::CONSTRUCTOR_ID, Ok(data.to_bytes()))
}

fn failure<R: tl::Identifiable>(code: i32, name: &str, value: Option<u32>) -> Step {
    Step::Rpc(
        R::CONSTRUCTOR_ID,
        Err(InvocationError::Rpc(RpcError {
            code,
            name: name.into(),
            value,
            caused_by: None,
        })),
    )
}

fn personal() -> tl::types::User {
    let mut user = raw_tl_user(101, Some("Example"), None, None);
    user.is_self = true;
    user
}

fn success() -> tl::enums::auth::LoginToken {
    tl::types::auth::LoginTokenSuccess {
        authorization: tl::types::auth::Authorization {
            setup_password_required: false,
            otherwise_relogin_days: None,
            tmp_sessions: None,
            future_auth_token: None,
            user: personal().into(),
        }
        .into(),
    }
    .into()
}

fn qr(expires: i32, byte: u8) -> Step {
    reply::<ExportLoginToken>(
        tl::types::auth::LoginToken {
            expires,
            token: vec![byte; 32],
        }
        .into(),
    )
}

fn approval() -> UpdatesLike {
    UpdatesLike::Updates(
        tl::types::UpdateShort {
            date: 101,
            update: tl::enums::Update::LoginToken,
        }
        .into(),
    )
}

fn phone_challenge() -> Step {
    reply::<SendCode>(
        tl::types::auth::SentCode {
            r#type: tl::types::auth::SentCodeTypeApp { length: 5 }.into(),
            phone_code_hash: "fake hash".into(),
            next_type: None,
            timeout: None,
        }
        .into(),
    )
}

fn two_step() -> Step {
    reply::<GetPassword>(
        tl::types::account::Password {
            has_recovery: false,
            has_secure_values: false,
            has_password: true,
            current_algo: Some(
                tl::types::PasswordKdfAlgoSha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow {
                    salt1: vec![],
                    salt2: vec![],
                    g: 2,
                    p: vec![1],
                }
                .into(),
            ),
            srp_b: Some(vec![1]),
            srp_id: Some(1),
            hint: Some("private hint".into()),
            email_unconfirmed_pattern: None,
            new_algo: tl::enums::PasswordKdfAlgo::Unknown,
            new_secure_algo: tl::enums::SecurePasswordKdfAlgo::Unknown,
            secure_random: vec![1],
            pending_reset_date: None,
            login_email_pattern: None,
        }
        .into(),
    )
}

const START: Input<'static> = Input::StartQr("fixture hash");
const POLL: Input<'static> = Input::PollQr("fixture hash");
const PHONE: Input<'static> = Input::Phone("+10000000000", "fixture hash");

#[tokio::test]
async fn qr_waits_for_approval_then_persists_the_home_dc_before_import() {
    let (rpc, mut flow, tx) = script([
        qr(130, 1),
        reply::<ExportLoginToken>(
            tl::types::auth::LoginTokenMigrateTo {
                dc_id: 3,
                token: vec![2; 32],
            }
            .into(),
        ),
        Step::Migrate(3),
        reply::<ImportLoginToken>(success()),
        reply::<GetUsers>(vec![personal().into()]),
    ]);
    assert!(
        matches!(flow.advance(&rpc,START,100).await,Ok(LoginStep::Qr{token,expires:130}) if token == [1;32])
    );
    assert!(flow.advance(&rpc, PHONE, 101).await.is_err());
    assert!(
        matches!(flow.advance(&rpc,POLL,101).await,Ok(LoginStep::Qr{token,expires:130}) if token == [1;32])
    );
    tx.send(approval()).await.expect("login update");
    assert!(matches!(
        flow.advance(&rpc, POLL, 102).await,
        Ok(LoginStep::Authorized)
    ));
    assert_eq!(flow.identity(&rpc).await.expect("current self").id, 101);
    assert!(flow.advance(&rpc, POLL, 103).await.is_err());
}

#[tokio::test]
async fn qr_expiry_replaces_token_and_requires_matching_live_personal_self() {
    let mut other = personal();
    other.id = 202;
    let (rpc, mut flow, _tx) = script([
        qr(130, 1),
        qr(160, 2),
        reply::<ExportLoginToken>(success()),
        reply::<GetUsers>(vec![other.into()]),
    ]);
    assert!(flow.advance(&rpc, START, 100).await.is_ok());
    assert!(flow.identity(&rpc).await.is_err());
    assert!(
        matches!(flow.advance(&rpc,POLL,130).await,Ok(LoginStep::Qr{token,expires:160}) if token == [2;32])
    );
    assert!(matches!(
        flow.advance(&rpc, POLL, 160).await,
        Ok(LoginStep::Authorized)
    ));
    assert!(flow.identity(&rpc).await.is_err());
}

#[tokio::test]
async fn phone_and_qr_handle_password_step_without_reusing_the_challenge() {
    for qr_login in [false, true] {
        let initial = if qr_login {
            qr(130, 1)
        } else {
            phone_challenge()
        };
        let need_password = if qr_login {
            failure::<ExportLoginToken>(401, "SESSION_PASSWORD_NEEDED", None)
        } else {
            failure::<SignIn>(401, "SESSION_PASSWORD_NEEDED", None)
        };
        let (rpc, mut flow, tx) = script([
            initial,
            need_password,
            two_step(),
            Step::Password,
            reply::<GetUsers>(vec![personal().into()]),
        ]);
        let input = if qr_login {
            assert!(matches!(
                flow.advance(&rpc, START, 100).await,
                Ok(LoginStep::Qr { .. })
            ));
            tx.send(approval()).await.expect("login update");
            POLL
        } else {
            assert!(matches!(
                flow.advance(&rpc, PHONE, 100).await,
                Ok(LoginStep::Code)
            ));
            assert!(flow.advance(&rpc, PHONE, 101).await.is_err());
            Input::Code("12345")
        };
        assert!(matches!(
            flow.advance(&rpc, input, 102).await,
            Ok(LoginStep::Password)
        ));
        assert!(flow.identity(&rpc).await.is_err());
        assert!(matches!(
            flow.advance(&rpc, Input::Password("fixture password"), 103)
                .await,
            Ok(LoginStep::Authorized)
        ));
        assert!(
            flow.advance(&rpc, Input::Password("fixture password"), 104)
                .await
                .is_err()
        );
        assert_eq!(flow.identity(&rpc).await.expect("new self").id, 101);
    }
}

#[tokio::test]
async fn denied_or_failed_login_ends_attempt_without_echoing_provider_payloads() {
    let (rpc, mut flow, _tx) = script([
        phone_challenge(),
        failure::<SignIn>(400, "PHONE_CODE_INVALID_SECRET", None),
    ]);
    assert!(flow.advance(&rpc, PHONE, 100).await.is_ok());
    let Err(error @ Error::Auth(_)) = flow.advance(&rpc, Input::Code("12345"), 101).await else {
        panic!("invalid code accepted")
    };
    assert!(!format!("{error:?}").contains("SECRET"));
    assert!(flow.advance(&rpc, Input::Code("12345"), 102).await.is_err());
    let (rpc, mut flow, _tx) = script([failure::<ExportLoginToken>(420, "FLOOD_WAIT", Some(75))]);
    assert!(matches!(
        flow.advance(&rpc, START, 100).await,
        Err(Error::RateLimit {
            retry_after_seconds: 75,
            ..
        })
    ));
    let (rpc, mut flow, _tx) = script([failure::<ExportLoginToken>(500, "SERVICE_SECRET", None)]);
    let Err(error @ Error::TelegramApi(_)) = flow.advance(&rpc, START, 100).await else {
        panic!("upstream failure")
    };
    assert!(!format!("{error:?}").contains("SECRET"));
}

#[tokio::test]
async fn current_self_distinguishes_telegram_revocation_from_temporary_failures() {
    for (code, reason) in [
        (401, "SESSION_REVOKED"),
        (401, "SESSION_EXPIRED"),
        (401, "AUTH_KEY_UNREGISTERED"),
        (406, "AUTH_KEY_DUPLICATED"),
    ] {
        let (rpc, _, _) = script([failure::<GetUsers>(code, reason, None)]);
        assert!(matches!(current_self(&rpc).await, Err(Error::Auth(_))));
    }
    let (rpc, _, _) = script([
        failure::<GetUsers>(420, "FLOOD_WAIT", Some(33)),
        failure::<GetUsers>(500, "INTERNAL", None),
        failure::<GetUsers>(400, "UNKNOWN", None),
        reply::<GetUsers>(vec![]),
        reply::<GetUsers>(vec![personal().into(), personal().into()]),
    ]);
    assert!(matches!(
        current_self(&rpc).await,
        Err(Error::RateLimit {
            retry_after_seconds: 33,
            ..
        })
    ));
    for _ in 0..4 {
        assert!(matches!(
            current_self(&rpc).await,
            Err(Error::TelegramApi(_))
        ));
    }
}

#[tokio::test]
async fn current_personal_self_requires_exactly_one_complete_positive_human() {
    let mut bot = personal();
    bot.bot = true;
    bot.bot_info_version = Some(1);
    let mut deleted = personal();
    deleted.deleted = true;
    let mut partial = personal();
    partial.min = true;
    let mut foreign = personal();
    foreign.is_self = false;
    let mut zero = personal();
    zero.id = 0;
    for users in [
        vec![],
        vec![personal().into(), personal().into()],
        vec![tl::types::UserEmpty { id: 101 }.into()],
        vec![bot.into()],
        vec![deleted.into()],
        vec![partial.into()],
        vec![foreign.into()],
        vec![zero.into()],
    ] {
        let (rpc, mut flow, _tx) = script([
            reply::<ExportLoginToken>(success()),
            reply::<GetUsers>(users),
        ]);
        assert!(flow.advance(&rpc, START, 100).await.is_ok());
        assert!(flow.identity(&rpc).await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn login_timeout_is_terminal_and_drop_cancels_the_receiver() {
    let (client, _runner, _dir) = super::super::client_fixture::stalled_client().await;
    let (tx, rx) = mpsc::channel::<UpdatesLike>(1);
    let mut login = DirectLogin {
        client,
        flow: Flow::new(1, rx.into(), &RateLimitConfig::default()),
    };
    assert!(matches!(
        login.start_qr("fixture").await,
        Err(Error::Timeout { .. })
    ));
    assert!(matches!(
        login.start_qr("fixture").await,
        Err(Error::Auth(_))
    ));
    drop(login);
    assert!(tx.send(approval()).await.is_err());
}

#[tokio::test]
async fn cancelled_login_keeps_migration_for_retirement_but_cannot_resume_authentication() {
    let root = tempfile::tempdir().expect("private generation");
    let file = root.path().join("login.session");
    let config: TelegramConfig = serde_json::from_value(serde_json::json!({
        "api_id": 1, "session_file": file
    }))
    .expect("login configuration");
    let login = DirectLogin::open(&config, &RateLimitConfig::default())
        .await
        .expect("fresh generation");
    let home = login.client.session().home_dc_id().expect("initial DC");
    let target = if home == 1 { 2 } else { 1 };
    login.client.migrate(target).await.expect("new home");
    let sender = login.client.runner_abort.clone();
    drop(login);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !sender.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dropping the login stops the sender");
    let reopened = TelegramClient::new_for_logout(&config)
        .await
        .expect("retirement session");
    assert_eq!(
        reopened.session().home_dc_id().expect("persisted DC"),
        target
    );
    reopened.close().await;
    drop(reopened);
    assert!(matches!(
        DirectLogin::open(&config, &RateLimitConfig::default()).await,
        Err(Error::Auth(_))
    ));
}

#[tokio::test]
async fn unsupported_delivery_never_prompts_for_a_phone_code() {
    let (rpc, mut flow, _tx) = script([reply::<SendCode>(
        tl::types::auth::SentCode {
            r#type: tl::types::auth::SentCodeTypeEmailCode {
                apple_signin_allowed: false,
                google_signin_allowed: false,
                email_pattern: "private hint".into(),
                length: 5,
                reset_available_period: None,
                reset_pending_date: None,
            }
            .into(),
            phone_code_hash: "secret".into(),
            next_type: None,
            timeout: None,
        }
        .into(),
    )]);
    assert!(matches!(
        flow.advance(&rpc, PHONE, 100).await,
        Err(Error::Auth(_))
    ));
    assert!(flow.advance(&rpc, Input::Code("01234"), 101).await.is_err());
}

fn constrained(tokens: u32) -> RateLimiter {
    RateLimiter::new(&RateLimitConfig {
        max_tokens: tokens,
        refill_rate: 0.0001,
        media_download_cost: 1,
        transcription_cost: 1,
        ..RateLimitConfig::default()
    })
}

#[tokio::test(start_paused = true)]
async fn exhausted_login_budget_still_permits_local_polls_and_bounds_the_next_network_wait() {
    let (rpc, mut flow, tx) = script([qr(130, 1)]);
    flow.limiter = constrained(1);
    assert!(matches!(
        flow.advance(&rpc, START, 100).await,
        Ok(LoginStep::Qr { .. })
    ));
    assert!(flow.limiter.try_available_tokens().expect("budget") < 1.0);
    for _ in 0..10 {
        assert!(matches!(
            flow.advance(&rpc, POLL, 101).await,
            Ok(LoginStep::Qr { .. })
        ));
    }
    tx.send(approval()).await.expect("approval");
    let started = tokio::time::Instant::now();
    assert!(matches!(
        with_timeout("login", 2, flow.advance(&rpc, POLL, 102)).await,
        Err(Error::Timeout { .. })
    ));
    assert_eq!(started.elapsed().as_secs(), 2);
}

#[tokio::test(start_paused = true)]
async fn import_and_password_information_each_need_an_additional_token() {
    for response in [
        reply::<ExportLoginToken>(
            tl::types::auth::LoginTokenMigrateTo {
                dc_id: 3,
                token: vec![1; 32],
            }
            .into(),
        ),
        failure::<ExportLoginToken>(401, "SESSION_PASSWORD_NEEDED", None),
    ] {
        let (rpc, mut flow, _tx) = script([response, Step::Migrate(3)]);
        flow.limiter = constrained(1);
        assert!(matches!(
            with_timeout("login", 2, flow.advance(&rpc, START, 100)).await,
            Err(Error::Timeout { .. })
        ));
    }
    let (rpc, mut flow, _tx) = script([
        phone_challenge(),
        failure::<SignIn>(401, "SESSION_PASSWORD_NEEDED", None),
        two_step(),
        Step::Password,
        reply::<GetUsers>(vec![personal().into()]),
    ]);
    flow.limiter = constrained(5);
    assert!(matches!(
        flow.advance(&rpc, PHONE, 100).await,
        Ok(LoginStep::Code)
    ));
    assert!(matches!(
        flow.advance(&rpc, Input::Code("12345"), 101).await,
        Ok(LoginStep::Password)
    ));
    assert!(matches!(
        flow.advance(&rpc, Input::Password("fixture password"), 102)
            .await,
        Ok(LoginStep::Authorized)
    ));
    assert_eq!(flow.identity(&rpc).await.expect("live self").id, 101);
    assert!(flow.limiter.try_available_tokens().expect("budget") < 1.0);
}

#[tokio::test]
async fn logout_does_not_create_a_missing_session() {
    let root = tempfile::tempdir().expect("private generation");
    let file = root.path().join("missing.session");
    let config: TelegramConfig = serde_json::from_value(serde_json::json!({
        "api_id": 1, "session_file": file
    }))
    .expect("logout configuration");
    assert!(matches!(
        TelegramClient::new_for_logout(&config).await,
        Err(Error::Auth(_))
    ));
    assert!(!file.exists());
}
