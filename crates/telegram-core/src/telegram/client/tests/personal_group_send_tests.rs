//! Real preflight, wire request and first poll, with offline Telegram replies.
use crate::config::TimeoutConfig;
use crate::telegram::client::send_personal::{
    PersonalReads, SenderLookup, lookup_senders, send_personal_with,
};
use crate::telegram::client::send_transport::{ReadContext, read_with};
use crate::telegram::client::send_transport_tests::{message, personal_ack, short};
use crate::telegram::sending::{DispatchGate, SendDeadline};
use crate::telegram::types::sending::{
    FailureDeliveryState, PersonalGroupText, SendFailure, SendFailureKind, SentMessage,
};
use crate::telegram::types::{ChannelId, MessageId, PeerNamespace, UserId};
use crate::test_helpers::{
    raw_tl_channel, raw_tl_channel_full, raw_tl_community, raw_tl_self_participant, raw_tl_user,
};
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
    Full,
    Participant,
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

enum Ack {
    Short,
    Full(Option<tl::enums::Peer>),
    Failure(Fault),
}

struct Fixture {
    ack: Ack,
    private_lookup: bool,
    full: Box<tl::types::ChannelFull>,
    full_chats: Option<Vec<tl::enums::Chat>>,
    full_users: Vec<tl::enums::User>,
    reply_chats: Vec<tl::enums::Chat>,
    reply_users: Vec<tl::enums::User>,
    membership: tl::types::channels::ChannelParticipant,
    resolve_secs: u64,
    full_reads: AtomicUsize,
    participant_reads: AtomicUsize,
    lookups: AtomicUsize,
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
            ack: Ack::Short,
            private_lookup: false,
            full: Box::new(raw_tl_channel_full(91)),
            full_chats: None,
            full_users: vec![],
            reply_chats: vec![],
            reply_users: vec![],
            membership: tl::types::channels::ChannelParticipant {
                participant: raw_tl_self_participant(101).into(),
                users: vec![me.clone().into()],
                chats: vec![],
            },
            resolve_secs: 5,
            full_reads: AtomicUsize::new(0),
            participant_reads: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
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

    fn private() -> Self {
        Self {
            private_lookup: true,
            ..Self::new()
        }
    }

    async fn read(&self, stage: Read) -> Result<(), InvocationError> {
        tokio::time::sleep(self.delay).await;
        if stage == Read::Identities && self.private_lookup {
            return Err(peer_invalid());
        }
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
            resolve_secs: self.resolve_secs,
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
            let ack = match &self.ack {
                Ack::Short => short(813, 1_700_000_001),
                Ack::Full(author) => personal_ack(sent.random_id, author.clone()),
                Ack::Failure(fault) => return Err(fault()),
            };
            Ok(ack.to_bytes())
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
        self.rejected_before_gate(true, kind).await
    }

    async fn rejected_before_gate(&self, reply: bool, kind: SendFailureKind) -> SendFailure {
        let error = self.send(reply).await.expect_err("refuse before gate");
        assert_eq!(error.kind(), kind);
        assert_eq!(error.delivery_state(), FailureDeliveryState::NotSent);
        assert_eq!(self.gates.load(Ordering::Relaxed), 0);
        assert_eq!(self.submissions.load(Ordering::Relaxed), 0);
        error
    }

    async fn assert_private_send(&self, reply: bool) {
        let receipt = self.send(reply).await.expect("verified personal sender");
        assert_eq!(receipt.message_id.get(), 813);
        assert_eq!(
            receipt.reply_to_message_id.map(|id| id.get()),
            reply.then_some(812)
        );
        assert_eq!(self.lookups.load(Ordering::Relaxed), 1);
        assert_eq!(self.full_reads.load(Ordering::Relaxed), 1);
        assert_eq!(self.participant_reads.load(Ordering::Relaxed), 1);
        assert_eq!(self.gates.load(Ordering::Relaxed), 1);
        assert_eq!(self.submissions.load(Ordering::Relaxed), 1);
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
        self.lookups.fetch_add(1, Ordering::Relaxed);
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
    async fn full_group(
        &self,
        request: tl::functions::channels::GetFullChannel,
    ) -> Result<tl::enums::messages::ChatFull, InvocationError> {
        self.full_reads.fetch_add(1, Ordering::Relaxed);
        self.check_channel(request.channel);
        self.read(Read::Full).await?;
        Ok(tl::types::messages::ChatFull {
            full_chat: (*self.full).clone().into(),
            chats: self
                .full_chats
                .clone()
                .unwrap_or_else(|| vec![self.group.clone().into()]),
            users: self.full_users.clone(),
        }
        .into())
    }
    async fn participant(
        &self,
        request: tl::functions::channels::GetParticipant,
    ) -> Result<tl::enums::channels::ChannelParticipant, InvocationError> {
        self.participant_reads.fetch_add(1, Ordering::Relaxed);
        self.check_channel(request.channel);
        assert!(matches!(
            request.participant,
            tl::enums::InputPeer::PeerSelf
        ));
        self.read(Read::Participant).await?;
        Ok(self.membership.clone().into())
    }
    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<tl::enums::messages::Messages, InvocationError> {
        assert_eq!(Some(peer.id), PeerId::channel(91));
        assert_eq!(id, 812);
        self.read(Read::Parents).await?;
        Ok(tl::types::messages::Messages {
            messages: self.parents.clone(),
            topics: vec![],
            chats: self.reply_chats.clone(),
            users: self.reply_users.clone(),
        }
        .into())
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_get_send_as_peer_invalid_is_distinct() {
    let mut f = Fixture::new();
    f.group.access_hash = Some(456);
    f.fault = Some((Read::Identities, peer_invalid));
    f.full_chats = Some(vec![]);
    f.rejected(SendFailureKind::SendForbidden).await;
    assert_eq!(f.full_reads.load(Ordering::Relaxed), 1);
    assert_eq!(f.participant_reads.load(Ordering::Relaxed), 0);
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
        (
            || {
                InvocationError::Rpc(
                    tl::types::RpcError {
                        error_code: 400,
                        error_message: "PEER_ID_INVALID_7".into(),
                    }
                    .into(),
                )
            },
            RecipientNotFound,
        ),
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
        assert_eq!(f.full_reads.load(Ordering::Relaxed), 0);
        assert_eq!(
            error.retry_after_seconds(),
            (kind == RateLimited).then_some(17)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_peer_invalid_requires_verified_self() {
    for reply in [false, true] {
        let mut f = Fixture::private();
        if !reply {
            f.ack = Ack::Full(Some(tl::types::PeerUser { user_id: 101 }.into()));
        }
        f.assert_private_send(reply).await;
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_accepts_identical_full_channel_rows_among_other_peers() {
    for reply in [false, true] {
        let mut f = Fixture::private();
        f.group.admin_rights = Some(admin_rights(1));
        f.membership.participant = admin().into();
        f.full.default_send_as = Some(tl::types::PeerUser { user_id: 101 }.into());
        f.full_chats = Some(vec![
            f.group.clone().into(),
            raw_tl_channel(92, "other", None).into(),
            f.group.clone().into(),
        ]);
        f.assert_private_send(reply).await;
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_distinguishes_basic_chats_from_channel_evidence() {
    let mut f = Fixture::private();
    let basic = tl::enums::Chat::Empty(tl::types::ChatEmpty { id: 91 });
    let other = tl::enums::Chat::Channel(raw_tl_channel(92, "other", None));
    f.full_chats = Some(vec![basic.clone(), other.clone(), f.group.clone().into()]);
    f.membership.chats = vec![other.clone()];
    f.reply_chats = vec![basic, other];
    f.assert_private_send(true).await;
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_accepts_identical_participant_group_rows() {
    let mut f = Fixture::private();
    f.membership.chats = vec![
        raw_tl_channel(92, "other", None).into(),
        f.group.clone().into(),
        f.group.clone().into(),
    ];
    f.assert_private_send(false).await;
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_rejects_conflicting_auxiliary_group_rows() {
    let group = Fixture::private().group;
    let conflicts: Vec<tl::enums::Chat> = vec![
        // Both records would individually satisfy the posting policy.
        tl::types::Channel {
            title: "different".into(),
            ..group.clone()
        }
        .into(),
        tl::types::Channel {
            min: true,
            ..group.clone()
        }
        .into(),
        tl::types::ChannelForbidden {
            broadcast: false,
            megagroup: true,
            monoforum: false,
            id: 91,
            access_hash: 123,
            title: "private".into(),
            until_date: None,
        }
        .into(),
        raw_tl_community(91, "community").into(),
    ];
    for conflict in conflicts {
        let mut full = Fixture::private();
        full.full_chats = Some(vec![group.clone().into(), conflict.clone()]);
        full.rejected_before_gate(false, SendFailureKind::SendForbidden)
            .await;
        assert_eq!(full.participant_reads.load(Ordering::Relaxed), 0);

        let mut participant = Fixture::private();
        participant.membership.chats = vec![conflict.clone(), group.clone().into()];
        participant
            .rejected_before_gate(false, SendFailureKind::SendForbidden)
            .await;

        let mut reply = Fixture::private();
        reply.reply_chats = vec![group.clone().into(), conflict, group.clone().into()];
        reply.rejected(SendFailureKind::SendForbidden).await;
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_uncertain_author_never_resubmits() {
    for author in [
        None,
        Some(tl::types::PeerUser { user_id: 102 }.into()),
        Some(tl::types::PeerChannel { channel_id: 101 }.into()),
    ] {
        let mut f = Fixture::private();
        f.ack = Ack::Full(author);
        let error = f.send(false).await.expect_err("unverified author");
        assert_eq!(error.kind(), SendFailureKind::DeliveryUnknown);
        assert_eq!(f.gates.load(Ordering::Relaxed), 1);
        assert_eq!(f.submissions.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_final_refusals_never_restart_lookup() {
    use SendFailureKind::{DeliveryUnknown, SendForbidden};
    let cases: &[(Fault, SendFailureKind)] = &[
        (|| rpc(400, "SEND_AS_PEER_INVALID"), SendForbidden),
        (peer_invalid, DeliveryUnknown),
        (|| InvocationError::Dropped("offline"), DeliveryUnknown),
    ];
    for &(fault, kind) in cases {
        let mut f = Fixture::private();
        f.ack = Ack::Failure(fault);
        let error = f.send(true).await.expect_err("no second attempt");
        assert_eq!(error.kind(), kind);
        assert!(!error.retryable());
        assert_eq!(f.lookups.load(Ordering::Relaxed), 1);
        assert_eq!(f.full_reads.load(Ordering::Relaxed), 1);
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 1);
        assert_eq!(f.gates.load(Ordering::Relaxed), 1);
        assert_eq!(f.submissions.load(Ordering::Relaxed), 1);
    }
}

fn admin_rights(flags: u32) -> tl::enums::ChatAdminRights {
    tl::types::ChatAdminRights::from_bytes(&flags.to_le_bytes())
        .expect("admin rights")
        .into()
}

fn banned_rights(flags: u32) -> tl::enums::ChatBannedRights {
    tl::types::ChatBannedRights::from_bytes(&u64::from(flags).to_le_bytes())
        .expect("ban")
        .into()
}

fn admin() -> tl::types::ChannelParticipantAdmin {
    tl::types::ChannelParticipantAdmin {
        is_self: true,
        can_edit: false,
        user_id: 101,
        inviter_id: Some(103),
        promoted_by: 103,
        date: 1_700_000_000,
        admin_rights: admin_rights(1),
        rank: None,
    }
}

impl Fixture {
    fn check_channel(&self, channel: tl::enums::InputChannel) {
        assert!(matches!(channel, tl::enums::InputChannel::Channel(c)
            if c.channel_id == 91 && Some(c.access_hash) == self.group.access_hash));
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_allows_consistent_member_admin_and_creator() {
    let roles: &[fn(&mut Fixture)] = &[
        |f| {
            f.membership.participant = tl::types::ChannelParticipant {
                user_id: 101,
                date: 1_700_000_000,
                subscription_until_date: None,
                rank: None,
            }
            .into()
        },
        |f| {
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = admin().into();
        },
        |f| {
            f.group.creator = true;
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = tl::types::ChannelParticipantCreator {
                user_id: 101,
                admin_rights: admin_rights(1),
                rank: None,
            }
            .into();
        },
    ];
    for role in roles {
        let mut f = Fixture::private();
        role(&mut f);
        f.full.default_send_as = Some(tl::types::PeerUser { user_id: 101 }.into());
        f.send(false).await.expect("explicit self");
        assert_eq!(f.submissions.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_rejects_public_linked_incomplete_or_changed_group() {
    let cases: &[fn(&mut tl::types::Channel)] = &[
        |g| g.id = 92,
        |g| g.username = Some("public".into()),
        |g| {
            g.usernames = Some(vec![
                tl::types::Username {
                    active: true,
                    editable: false,
                    deletable: false,
                    expired: false,
                    username: "alias".into(),
                }
                .into(),
            ])
        },
        |g| g.has_link = true,
        |g| g.has_geo = true,
        |g| g.linked_monoforum_id = Some(92),
        |g| g.linked_community_id = Some(92),
        |g| g.broadcast = true,
        |g| g.megagroup = false,
        |g| g.forum = true,
        |g| g.monoforum = true,
        |g| g.gigagroup = true,
        |g| g.min = true,
        |g| g.left = true,
        |g| g.date = 0,
        |g| g.access_hash = Some(0),
        |g| g.access_hash = None,
        |g| g.creator = true,
        |g| g.restricted = true,
        |g| g.send_paid_messages_stars = Some(1),
        |g| g.subscription_until_date = Some(1234),
        |g| g.admin_rights = Some(admin_rights(1 << 10)),
        |g| g.banned_rights = Some(banned_rights(1)),
        |g| g.banned_rights = Some(banned_rights(2)),
        |g| g.banned_rights = Some(banned_rights(1 << 25)),
        |g| g.default_banned_rights = Some(banned_rights(1)),
        |g| g.default_banned_rights = Some(banned_rights(2)),
        |g| g.default_banned_rights = Some(banned_rights(1 << 25)),
    ];
    for change in cases {
        let mut f = Fixture::private();
        let mut refreshed = f.group.clone();
        change(&mut refreshed);
        f.full_chats = Some(vec![refreshed.into()]);
        f.rejected(SendFailureKind::SendForbidden).await;
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 0);
        let mut f = Fixture::private();
        change(&mut f.group);
        f.rejected(SendFailureKind::SendForbidden).await;
        assert_eq!(f.full_reads.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_requires_matching_full_record_and_personal_default() {
    let cases: &[fn(&mut Fixture)] = &[
        |f| f.full.id = 92,
        |f| {
            f.full_users = vec![
                tl::types::User {
                    id: 102,
                    ..f.me.clone()
                }
                .into(),
            ]
        },
        |f| f.full.blocked = true,
        |f| f.full.linked_chat_id = Some(92),
        |f| f.full.send_paid_messages_stars = Some(1),
        |f| f.full.default_send_as = Some(tl::types::PeerUser { user_id: 102 }.into()),
        |f| f.full.default_send_as = Some(tl::types::PeerChannel { channel_id: 101 }.into()),
        |f| f.full.default_send_as = Some(tl::types::PeerChat { chat_id: 101 }.into()),
        |f| f.full_users = vec![f.me.clone().into(); 2],
        |f| f.full_chats = Some(vec![]),
        |f| f.full_chats = Some(vec![tl::types::ChatEmpty { id: 91 }.into()]),
        |f| {
            let mut stale = f.group.clone();
            stale.access_hash = Some(456);
            f.full_chats = Some(vec![stale.into(); 2]);
        },
        |f| {
            let mut stale = f.group.clone();
            stale.date -= 1;
            f.full_chats = Some(vec![stale.into()]);
        },
        |f| {
            f.full_chats = Some(vec![
                tl::types::Channel {
                    admin_rights: Some(admin_rights(1)),
                    ..f.group.clone()
                }
                .into(),
            ])
        },
    ];
    for change in cases {
        let mut f = Fixture::private();
        change(&mut f);
        f.rejected(SendFailureKind::SendForbidden).await;
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_rejects_contradictory_or_inactive_participants() {
    let cases: &[fn(&mut Fixture)] = &[
        |f| f.membership.users.clear(),
        |f| f.membership.users.push(f.me.clone().into()),
        |f| {
            f.membership.users = vec![
                tl::types::User {
                    deleted: true,
                    ..f.me.clone()
                }
                .into(),
            ]
        },
        |f| {
            f.membership.users = vec![
                tl::types::User {
                    id: 102,
                    ..f.me.clone()
                }
                .into(),
            ]
        },
        |f| {
            f.membership.chats = vec![
                tl::types::Channel {
                    left: true,
                    ..f.group.clone()
                }
                .into(),
            ]
        },
        |f| f.membership.participant = raw_tl_self_participant(102).into(),
        |f| {
            f.membership.participant = tl::types::ChannelParticipantSelf {
                date: 0,
                ..raw_tl_self_participant(101)
            }
            .into()
        },
        |f| {
            f.membership.participant = tl::types::ChannelParticipantSelf {
                subscription_until_date: Some(1234),
                ..raw_tl_self_participant(101)
            }
            .into()
        },
        |f| {
            f.membership.participant = tl::types::ChannelParticipantLeft {
                peer: tl::types::PeerUser { user_id: 101 }.into(),
            }
            .into()
        },
        |f| {
            f.membership.participant = tl::types::ChannelParticipantBanned {
                left: false,
                peer: tl::types::PeerUser { user_id: 101 }.into(),
                kicked_by: 103,
                date: 1234,
                banned_rights: banned_rights(1 << 25),
                rank: None,
            }
            .into()
        },
        |f| f.group.admin_rights = Some(admin_rights(1)),
        |f| f.membership.participant = admin().into(),
        |f| {
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = tl::types::ChannelParticipantAdmin {
                is_self: false,
                ..admin()
            }
            .into();
        },
        |f| {
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = tl::types::ChannelParticipantAdmin {
                admin_rights: admin_rights(1 << 10),
                ..admin()
            }
            .into();
        },
        |f| {
            f.group.admin_rights = Some(admin_rights(2));
            f.membership.participant = admin().into();
        },
        |f| {
            f.group.creator = true;
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = admin().into();
        },
        |f| {
            f.group.admin_rights = Some(admin_rights(1));
            f.membership.participant = tl::types::ChannelParticipantCreator {
                user_id: 101,
                admin_rights: admin_rights(1),
                rank: None,
            }
            .into();
        },
    ];
    for change in cases {
        let mut f = Fixture::private();
        change(&mut f);
        f.rejected(SendFailureKind::SendForbidden).await;
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_checks_newer_evidence_on_valid_replies() {
    let changes: &[fn(&mut tl::types::Channel)] = &[
        |g| g.username = Some("public".into()),
        |g| g.left = true,
        |g| g.admin_rights = Some(admin_rights(1 << 10)),
        |g| g.default_banned_rights = Some(banned_rights(1 << 25)),
        |g| g.access_hash = Some(456),
    ];
    for change in changes {
        let mut f = Fixture::private();
        let mut newer = f.group.clone();
        change(&mut newer);
        f.reply_chats = vec![newer.into()];
        f.rejected(SendFailureKind::SendForbidden).await;
    }
    let mut duplicate = Fixture::private();
    duplicate.reply_users = vec![duplicate.me.clone().into(); 2];
    duplicate.rejected(SendFailureKind::SendForbidden).await;
    let mut stale = Fixture::private();
    stale.reply_users = vec![
        tl::types::User {
            deleted: true,
            ..stale.me.clone()
        }
        .into(),
    ];
    stale.rejected(SendFailureKind::SendForbidden).await;

    let mut valid = Fixture::private();
    valid.reply_chats = vec![
        valid.group.clone().into(),
        raw_tl_channel(92, "other", None).into(),
        valid.group.clone().into(),
    ];
    valid.reply_users = vec![
        raw_tl_user(102, None, None, None).into(),
        valid.me.clone().into(),
    ];
    valid.assert_private_send(true).await;
    let mut listed = Fixture::new();
    listed.reply_chats = vec![
        tl::types::Channel {
            username: Some("public".into()),
            ..listed.group.clone()
        }
        .into(),
    ];
    listed
        .send(true)
        .await
        .expect("listed self in a public group");
}

#[tokio::test(start_paused = true)]
async fn personal_group_send_private_preserves_errors_deadlines_and_reply_checks() {
    use SendFailureKind::{RateLimited, SendForbidden, Unauthenticated, Unavailable};
    let cases: &[(Fault, SendFailureKind)] = &[
        (|| rpc(400, "USER_NOT_PARTICIPANT"), SendForbidden),
        (|| rpc(401, "SESSION_REVOKED"), Unauthenticated),
        (|| InvocationError::Dropped("offline"), Unavailable),
        (|| rpc(420, "FLOOD_WAIT"), RateLimited),
    ];
    for stage in [Read::Full, Read::Participant] {
        for &(fault, kind) in cases {
            let mut f = Fixture::private();
            f.fault = Some((stage, fault));
            let error = f.rejected(kind).await;
            assert_eq!(
                error.retry_after_seconds(),
                (kind == RateLimited).then_some(17)
            );
        }
    }
    for (cap, delay, seconds) in [(2, 450, 2), (5, 650, 3)] {
        let mut f = Fixture::private();
        f.resolve_secs = cap;
        f.delay = Duration::from_millis(delay);
        let start = tokio::time::Instant::now();
        f.rejected(SendFailureKind::Timeout).await;
        assert_eq!(start.elapsed(), Duration::from_secs(seconds));
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 1);
    }
    for parents in [
        vec![],
        vec![
            tl::types::MessageEmpty {
                id: 812,
                peer_id: None,
            }
            .into(),
        ],
    ] {
        let mut f = Fixture::private();
        f.parents = parents;
        f.rejected(SendFailureKind::InvalidReplyTarget).await;
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 1);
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
        assert_eq!(fixture.full_reads.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.participant_reads.load(Ordering::Relaxed), 0);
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
        assert_eq!(f.full_reads.load(Ordering::Relaxed), 0);
        assert_eq!(f.participant_reads.load(Ordering::Relaxed), 0);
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
