//! Real preflight, wire request and first poll, with offline Telegram replies.
use crate::config::TimeoutConfig;
use crate::telegram::client::send_personal::{
    PersonalReads, SenderLookup, lookup_senders, send_personal_with,
};
use crate::telegram::client::send_transport::{ReadContext, read_with};
use crate::telegram::client::send_transport_tests::{message, short};
use crate::telegram::sending::{DispatchGate, SendDeadline};
use crate::telegram::types::sending::{
    PersonalGroupText, SendFailure, SendFailureKind, SentMessage,
};
use crate::telegram::types::{ChannelId, MessageId, PeerNamespace, UserId};
use crate::test_helpers::{raw_tl_channel, raw_tl_user};
use grammers_client::tl::{self, Deserializable as _, Serializable as _};
use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::types::{PeerId, PeerRef};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Read {
    Users,
    Group,
    Identities,
    Parents,
}

fn rpc(code: i32, name: &str) -> InvocationError {
    InvocationError::Rpc(RpcError {
        code,
        name: name.into(),
        value: (code == 420).then_some(17),
        caused_by: None,
    })
}

fn peer_invalid() -> InvocationError {
    rpc(400, "PEER_ID_INVALID")
}

type Fault = fn() -> InvocationError;

struct Fixture {
    fault: Option<(Read, Fault)>,
    me: tl::types::User,
    group: tl::types::Channel,
    replacement: Option<Vec<tl::enums::Chat>>,
    identities: Vec<tl::enums::SendAsPeer>,
    parents: Vec<tl::enums::Message>,
    delay: Duration,
    gates: AtomicUsize,
    submissions: AtomicUsize,
}

impl Fixture {
    fn new() -> Self {
        let mut me = raw_tl_user(101, None, None, None);
        me.is_self = true;
        let mut group = raw_tl_channel(91, "private", None);
        group.date = 1_700_000_000;
        group.megagroup = true;
        group.broadcast = false;
        group.access_hash = Some(123);
        Self {
            fault: None,
            me,
            group,
            replacement: None,
            identities: vec![
                tl::types::SendAsPeer {
                    premium_required: false,
                    peer: tl::types::PeerChannel { channel_id: 101 }.into(),
                }
                .into(),
                tl::types::SendAsPeer {
                    premium_required: false,
                    peer: tl::types::PeerUser { user_id: 101 }.into(),
                }
                .into(),
            ],
            parents: vec![message(812, 1234, PeerNamespace::Channel)],
            delay: Duration::ZERO,
            gates: AtomicUsize::new(0),
            submissions: AtomicUsize::new(0),
        }
    }

    async fn read(&self, stage: Read) -> Result<(), InvocationError> {
        tokio::time::sleep(self.delay).await;
        if let Some((failed, error)) = self.fault
            && stage == failed
        {
            return Err(error());
        }
        Ok(())
    }

    async fn send(&self, reply: bool) -> Result<SentMessage, SendFailure> {
        let request = request(" *Через 5 минут* ".into(), reply.then_some(812))?;
        let timeouts = TimeoutConfig {
            send_secs: 30,
            upload_send_secs: 120,
            resolve_secs: 5,
            history_secs: 5,
            search_secs: 5,
            download_secs: 5,
        };
        let submit = |body: Vec<u8>| async move {
            assert_eq!(self.gates.load(Ordering::Relaxed), 1);
            self.submissions.fetch_add(1, Ordering::Relaxed);
            let sent =
                tl::functions::messages::SendMessage::from_bytes(&body[4..]).expect("sendMessage");
            assert!(matches!(sent.send_as, Some(tl::enums::InputPeer::PeerSelf)));
            assert!(
                matches!(sent.peer, tl::enums::InputPeer::Channel(c) if c.channel_id == 91 && c.access_hash == 123)
            );
            assert!(sent.no_webpage && !sent.silent && !sent.allow_paid_floodskip);
            assert!(
                sent.allow_paid_stars.is_none()
                    && sent.entities.is_none()
                    && sent.schedule_date.is_none()
            );
            assert_eq!(sent.message, " *Через 5 минут* ");
            assert_ne!(sent.random_id, 0);
            if reply {
                assert!(
                    matches!(sent.reply_to, Some(tl::enums::InputReplyTo::Message(r)) if r.reply_to_msg_id == 812 && r.top_msg_id.is_none() && r.reply_to_peer_id.is_none())
                );
            } else {
                assert!(sent.reply_to.is_none());
            }
            Ok(short(813, 1700000001).to_bytes())
        };
        send_personal_with(
            self,
            &request,
            SendDeadline::new(3)?,
            &timeouts,
            self,
            submit,
        )
        .await
    }

    async fn rejected(&self, kind: SendFailureKind) -> SendFailure {
        let error = self.send(true).await.expect_err("refuse before gate");
        assert_eq!(error.kind(), kind);
        assert_eq!(self.gates.load(Ordering::Relaxed), 0);
        assert_eq!(self.submissions.load(Ordering::Relaxed), 0);
        error
    }
}

fn request(text: String, reply: Option<i64>) -> Result<PersonalGroupText, SendFailure> {
    PersonalGroupText::try_new(
        UserId::new(101).expect("sender"),
        ChannelId::new(91).expect("group"),
        reply.map(|id| MessageId::new(id).expect("positive reply")),
        text,
    )
}

#[async_trait::async_trait]
impl DispatchGate for Fixture {
    async fn submit(&self, enqueue: &mut (dyn FnMut() + Send)) -> Result<(), SendFailure> {
        self.gates.fetch_add(1, Ordering::Relaxed);
        enqueue();
        Ok(())
    }
}

impl PersonalReads for Fixture {
    async fn users(&self) -> Result<Vec<tl::enums::User>, SendFailure> {
        read_with(ReadContext::PersonalGroup, self.read(Read::Users)).await?;
        Ok(vec![self.me.clone().into()])
    }
    async fn group(&self, peer: PeerId) -> Result<Vec<tl::enums::Chat>, SendFailure> {
        assert_eq!(Some(peer), PeerId::channel(91));
        read_with(ReadContext::PersonalGroup, self.read(Read::Group)).await?;
        Ok(self
            .replacement
            .clone()
            .unwrap_or_else(|| vec![self.group.clone().into()]))
    }
    async fn identities(&self, peer: PeerRef) -> Result<SenderLookup, SendFailure> {
        lookup_senders(peer, async |request| {
            let wire = request.to_bytes();
            let lookup = tl::functions::channels::GetSendAs::from_bytes(&wire[4..]).expect("getSendAs");
            assert!(!lookup.for_paid_reactions && !lookup.for_live_stories);
            assert!(matches!(lookup.peer, tl::enums::InputPeer::Channel(c)
                if c.channel_id == 91 && c.access_hash != 0 && Some(c.access_hash) == self.group.access_hash));
            self.read(Read::Identities).await?;
            Ok(tl::types::channels::SendAsPeers {
                peers: self.identities.clone(),
                chats: vec![],
                users: vec![],
            }.into())
        }).await
    }
    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<Vec<tl::enums::Message>, InvocationError> {
        assert_eq!(Some(peer.id), PeerId::channel(91));
        assert_eq!(id, 812);
        self.read(Read::Parents).await?;
        Ok(self.parents.clone())
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_get_send_as_peer_invalid_is_distinct() {
    let mut f = Fixture::new();
    f.group.access_hash = Some(456);
    f.fault = Some((Read::Identities, peer_invalid));
    f.rejected(SendFailureKind::SendForbidden).await;
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_preserves_read_errors_outside_exact_lookup_failure() {
    use SendFailureKind::{
        InvalidReplyTarget, RateLimited, RecipientNotFound, SendForbidden, Unauthenticated,
        Unavailable,
    };
    for (stage, kind) in [
        (Read::Users, RecipientNotFound),
        (Read::Group, RecipientNotFound),
        (Read::Parents, InvalidReplyTarget),
    ] {
        let mut f = Fixture::new();
        f.fault = Some((stage, peer_invalid));
        f.rejected(kind).await;
    }
    let cases: &[(Fault, SendFailureKind)] = &[
        (|| rpc(403, "PEER_ID_INVALID"), RecipientNotFound),
        (|| rpc(400, "CHANNEL_INVALID"), RecipientNotFound),
        (|| rpc(400, "CHANNEL_PRIVATE"), SendForbidden),
        (|| rpc(401, "SESSION_REVOKED"), Unauthenticated),
        (|| InvocationError::Dropped("offline"), Unavailable),
        (|| rpc(420, "FLOOD_WAIT"), RateLimited),
    ];
    for &(fault, kind) in cases {
        let mut f = Fixture::new();
        f.fault = Some((Read::Identities, fault));
        let error = f.rejected(kind).await;
        assert_eq!(
            error.retry_after_seconds(),
            (kind == RateLimited).then_some(17)
        );
    }
}

#[test]
fn personal_group_send_local_limits_and_redaction() {
    let valid = request("🚕".repeat(2048), None).expect("4096 UTF-16 units");
    assert!(!format!("{valid:?}").contains("🚕"));
    for invalid in [
        request("🚕".repeat(2049), None),
        request("  \n".into(), None),
        request("ok".into(), Some(i64::from(i32::MAX) + 1)),
    ] {
        assert_eq!(
            invalid.expect_err("invalid local input").kind(),
            SendFailureKind::InvalidInput
        );
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_overrides_default_channel_persona() {
    for reply in [false, true] {
        let fixture = Fixture::new();
        let receipt = fixture.send(reply).await.expect("one personal send");
        assert_eq!(receipt.message_id.get(), 813);
        assert_eq!(
            receipt.reply_to_message_id.map(|id| id.get()),
            reply.then_some(812)
        );
        assert_eq!(fixture.submissions.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_requires_self_and_joined_megagroup() {
    let rejected = SendFailureKind::SendForbidden;
    let cases: &[fn(&mut Fixture)] = &[
        |f| f.me.id = 102,
        |f| f.me.is_self = false,
        |f| f.me.bot = true,
        |f| f.me.deleted = true,
        |f| f.me.min = true,
        |f| f.group.id = 92,
        |f| f.group.megagroup = false,
        |f| f.group.broadcast = true,
        |f| f.group.left = true,
        |f| f.group.min = true,
        |f| f.group.forum = true,
        |f| f.group.monoforum = true,
        |f| f.group.gigagroup = true,
        |f| f.group.date = 0,
        |f| f.group.access_hash = None,
        |f| f.group.send_paid_messages_stars = Some(1),
        |f| f.replacement = Some(vec![]),
        |f| f.replacement = Some(vec![f.group.clone().into(), f.group.clone().into()]),
        |f| f.identities.clear(),
        |f| f.identities.truncate(1),
        |f| f.identities.push(f.identities[1].clone()),
        |f| {
            let tl::enums::SendAsPeer::Peer(peer) = &mut f.identities[1];
            peer.premium_required = true;
        },
        |f| {
            // Telegram chatAdminRights flag 10 denotes anonymous posting.
            f.group.admin_rights = Some(
                tl::types::ChatAdminRights::from_bytes(&1024_u32.to_le_bytes())
                    .expect("anonymous admin")
                    .into(),
            );
        },
        |f| {
            // chatBannedRights flag 25 denies plain text, until_date zero.
            f.group.banned_rights = Some(
                tl::types::ChatBannedRights::from_bytes(&(1_u64 << 25).to_le_bytes())
                    .expect("text ban")
                    .into(),
            );
        },
    ];
    for change in cases {
        let mut f = Fixture::new();
        change(&mut f);
        f.rejected(rejected).await;
    }
    for migrated in [false, true] {
        let mut f = Fixture::new();
        f.replacement = Some(vec![
            tl::types::Chat {
                creator: false,
                left: false,
                deactivated: false,
                call_active: false,
                call_not_empty: false,
                noforwards: false,
                id: 91,
                title: "private".into(),
                photo: tl::enums::ChatPhoto::Empty,
                participants_count: 2,
                date: 1234,
                version: 1,
                migrated_to: migrated.then_some(
                    tl::types::InputChannel {
                        channel_id: 92,
                        access_hash: 123,
                    }
                    .into(),
                ),
                admin_rights: None,
                default_banned_rights: None,
            }
            .into(),
        ]);
        f.rejected(rejected).await;
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_rejects_missing_invalid_or_ambiguous_reply() {
    for parents in [
        vec![],
        vec![message(812, 1234, PeerNamespace::Chat)],
        vec![message(811, 1234, PeerNamespace::Channel)],
        vec![message(812, 1234, PeerNamespace::Channel); 2],
        vec![
            tl::types::MessageEmpty {
                id: 812,
                peer_id: None,
            }
            .into(),
        ],
        vec![crate::test_helpers::raw_tl_message(812, 1234, 91)],
    ] {
        let mut f = Fixture::new();
        f.parents = parents;
        f.rejected(SendFailureKind::InvalidReplyTarget).await;
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_does_not_renew_deadline_between_reads() {
    let mut f = Fixture::new();
    f.delay = Duration::from_millis(850);
    let start = tokio::time::Instant::now();
    f.rejected(SendFailureKind::Timeout).await;
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_honors_account_limit_before_any_telegram_read() {
    use crate::operations::{AccountLimits, AccountOperations, OperationContext};
    use crate::rate_limiter::MockRateLimiterTrait;
    use std::sync::Arc;
    let (client, _runner, _root) = crate::telegram::client::stalled_client().await;
    let mut limiter = MockRateLimiterTrait::new();
    limiter
        .expect_acquire()
        .with(mockall::predicate::eq(3))
        .once()
        .returning(|_| {
            Err(crate::error::Error::RateLimit {
                retry_after_seconds: 17,
                detail: String::new(),
            })
        });
    let operations = AccountOperations::new(
        Arc::new(client),
        Arc::new(limiter),
        AccountLimits::default(),
    );
    let request = request("hello".into(), None).expect("valid request");
    let gate = Fixture::new();
    let deadline = SendDeadline::new(3).expect("budget");
    let context = OperationContext::new(
        deadline.instant(),
        tokio_util::sync::CancellationToken::new(),
    );
    let result = operations
        .send_personal_group_text(&request, &context, &gate, 3)
        .await
        .expect_err("limited");
    assert_eq!(result.kind(), SendFailureKind::RateLimited);
    assert_eq!(result.retry_after_seconds(), Some(17));
    assert_eq!(gate.gates.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_api_fixture_exercises_real_charging_gate_and_ack() {
    use crate::operations::{AccountLimits, AccountOperations, OperationContext};
    use crate::test_helpers::permissive_limiter;
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber as _;
    struct SuccessfulSubmission;
    #[async_trait::async_trait]
    impl crate::telegram::client::client_fixture::PersonalSendFixture for SuccessfulSubmission {
        async fn before_gate(&self) {}
        async fn submit(&self) -> Result<(), SendFailure> {
            tracing::trace!(target: "grammers_client", "provider-secret");
            tokio::task::yield_now().await;
            tracing::error!(target: "grammers_mtsender", "session-secret");
            Ok(())
        }
    }
    let (mut client, _runner, _root) = crate::telegram::client::stalled_client().await;
    client.set_personal_send_fixture(Arc::new(SuccessfulSubmission));
    let operations = AccountOperations::new(
        Arc::new(client),
        Arc::new(permissive_limiter()),
        AccountLimits::default(),
    );
    let request = request("draft-secret".into(), Some(812)).expect("valid request");
    let gate = Fixture::new();
    let deadline = SendDeadline::new(3).expect("budget");
    let context = OperationContext::new(
        deadline.instant(),
        tokio_util::sync::CancellationToken::new(),
    );
    let capture = super::Capture(Arc::new(std::sync::Mutex::new(Vec::new())));
    let output = Arc::clone(&capture.0);
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || capture.clone())
        .finish();
    let sent = operations
        .send_personal_group_text(&request, &context, &gate, 3)
        .with_subscriber(subscriber)
        .await
        .expect("sent");
    let bytes = output.lock().expect("capture");
    let logs = String::from_utf8_lossy(&bytes);
    assert!(!logs.contains("secret"));
    assert!(logs.contains("personal_group_send"));
    assert_eq!(gate.gates.load(Ordering::Relaxed), 1);
    assert_eq!(sent.message_id.get(), 813);
    assert_eq!(sent.date.unix_seconds(), 1_798_329_601);
}
