//! Verified personal posting for the restricted hosted supergroup route.

use super::TelegramClient;
use super::ops_send::prepare_text_request;
use super::resolve_recipient::ResolvedRecipient;
use super::send_diagnostics::{private_rpc, stage_result};
use super::send_receipt::ExpectedSend;
use super::send_targets::{personal_reply, validate_targets_with};
use super::send_transport::{
    PreparedFinalSend, ReadContext, classify_read_error, random_id, read_with, submit_maybe_gated,
};
use crate::config::TimeoutConfig;
use crate::telegram::sending::{DispatchGate, SendDeadline, SendStage};
use crate::telegram::types::sending::{
    ContentKind, PersonalGroupText, SendFailure, SendFailureKind, SentMessage,
};
use grammers_client::tl::{self, Serializable as _};
use grammers_mtsender::InvocationError;
use grammers_session::Session as _;
use grammers_session::types::{PeerId, PeerRef};

fn forbidden() -> SendFailure {
    SendFailure::not_sent(SendFailureKind::SendForbidden, None)
}

pub(super) enum SenderLookup {
    Listed(Vec<tl::enums::SendAsPeer>),
    PeerInvalid,
}

pub(super) async fn lookup_senders(
    peer: PeerRef,
    invoke: impl AsyncFnOnce(
        tl::functions::channels::GetSendAs,
    ) -> Result<tl::enums::channels::SendAsPeers, InvocationError>,
) -> Result<SenderLookup, SendFailure> {
    let request = tl::functions::channels::GetSendAs {
        for_paid_reactions: false,
        for_live_stories: false,
        peer: peer.into(),
    };
    match invoke(request).await {
        Ok(tl::enums::channels::SendAsPeers::Peers(result)) => {
            Ok(SenderLookup::Listed(result.peers))
        }
        // grammers extracts numeric suffixes from the name into value.
        Err(InvocationError::Rpc(rpc))
            if rpc.code == 400 && rpc.name == "PEER_ID_INVALID" && rpc.value.is_none() =>
        {
            Ok(SenderLookup::PeerInvalid)
        }
        Err(error) => Err(classify_read_error(error, ReadContext::PersonalGroup)),
    }
}

// Retain raw evidence, including duplicate rows, through the policy checks.
pub(super) trait PersonalReads {
    async fn users(&self) -> Result<Vec<tl::enums::User>, SendFailure>;
    async fn group(&self, peer: PeerId) -> Result<Vec<tl::enums::Chat>, SendFailure>;
    async fn identities(&self, peer: PeerRef) -> Result<SenderLookup, SendFailure>;
    async fn full_group(
        &self,
        request: tl::functions::channels::GetFullChannel,
    ) -> Result<tl::enums::messages::ChatFull, InvocationError>;
    async fn participant(
        &self,
        request: tl::functions::channels::GetParticipant,
    ) -> Result<tl::enums::channels::ChannelParticipant, InvocationError>;
    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<tl::enums::messages::Messages, InvocationError>;
}

impl PersonalReads for TelegramClient {
    async fn users(&self) -> Result<Vec<tl::enums::User>, SendFailure> {
        read_with(
            ReadContext::PersonalGroup,
            self.client.invoke(&tl::functions::users::GetUsers {
                id: vec![tl::enums::InputUser::UserSelf],
            }),
        )
        .await
    }

    async fn group(&self, peer: PeerId) -> Result<Vec<tl::enums::Chat>, SendFailure> {
        let channel = self
            .group_input_channel(peer)
            .await
            .map_err(|_| SendFailure::not_sent(SendFailureKind::Unavailable, None))?
            .ok_or_else(forbidden)?;
        let response = read_with(
            ReadContext::PersonalGroup,
            self.client
                .invoke(&tl::functions::channels::GetChannels { id: vec![channel] }),
        )
        .await?;
        match response {
            tl::enums::messages::Chats::Chats(result) => Ok(result.chats),
            tl::enums::messages::Chats::Slice(result) if result.count == 1 => Ok(result.chats),
            _ => Err(forbidden()),
        }
    }

    async fn identities(&self, peer: PeerRef) -> Result<SenderLookup, SendFailure> {
        lookup_senders(peer, async |request| self.client.invoke(&request).await).await
    }

    async fn full_group(
        &self,
        request: tl::functions::channels::GetFullChannel,
    ) -> Result<tl::enums::messages::ChatFull, InvocationError> {
        self.client.invoke(&request).await
    }

    async fn participant(
        &self,
        request: tl::functions::channels::GetParticipant,
    ) -> Result<tl::enums::channels::ChannelParticipant, InvocationError> {
        self.client.invoke(&request).await
    }

    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<tl::enums::messages::Messages, InvocationError> {
        self.client
            .invoke(&tl::functions::channels::GetMessages {
                channel: peer.into(),
                id: vec![tl::types::InputMessageId { id }.into()],
            })
            .await
    }
}

async fn verify_sender_and_group(
    reads: &impl PersonalReads,
    request: &PersonalGroupText,
    deadline: SendDeadline,
) -> Result<(ResolvedRecipient, Option<Box<tl::types::Channel>>), SendFailure> {
    let users = deadline.run(SendStage::Resolve, reads.users()).await?;
    let [tl::enums::User::User(me)] = users.as_slice() else {
        return Err(forbidden());
    };
    if !personal_user(me, request.sender().get()) {
        return Err(forbidden());
    }
    let id = request.supergroup().get();
    let peer = PeerId::channel(id).ok_or_else(forbidden)?;
    let rows = deadline.run(SendStage::Resolve, reads.group(peer)).await?;
    let (recipient, group) = ResolvedRecipient::personal_group(id, &rows)?;
    let private_group = match deadline
        .run(SendStage::Resolve, reads.identities(recipient.reference))
        .await?
    {
        SenderLookup::Listed(peers) => {
            verify_listed_self(&peers, me)?;
            None
        }
        SenderLookup::PeerInvalid => {
            verify_private_self(reads, group, recipient.reference, me, deadline).await?;
            // Only a reply has a later read that can contradict this snapshot.
            request
                .message()
                .options
                .reply_to_message_id
                .map(|_| Box::new(group.clone()))
        }
    };
    Ok((recipient, private_group))
}

fn personal_user(user: &tl::types::User, id: i64) -> bool {
    user.is_self && !user.bot && !user.min && !user.deleted && user.id == id
}

fn verify_listed_self(
    peers: &[tl::enums::SendAsPeer],
    me: &tl::types::User,
) -> Result<(), SendFailure> {
    let mut personal = peers
        .iter()
        .filter_map(|tl::enums::SendAsPeer::Peer(identity)| {
            matches!(&identity.peer, tl::enums::Peer::User(user) if user.user_id == me.id)
                .then_some(identity)
        });
    let identity = personal.next().ok_or_else(forbidden)?;
    if personal.next().is_some() || (identity.premium_required && !me.premium) {
        return Err(forbidden());
    }
    Ok(())
}

// Apply these narrower requirements only when Telegram could not list the senders.
fn require_private(group: &tl::types::Channel) -> Result<(), SendFailure> {
    if group.username.is_some()
        || group
            .usernames
            .iter()
            .flatten()
            .any(|tl::enums::Username::Username(alias)| alias.active)
        || group.has_link
        || group.has_geo
        || group.linked_monoforum_id.is_some()
        || group.linked_community_id.is_some()
        || group.restricted
        || group.restriction_reason.is_some()
        || group.banned_rights.is_some()
        || group.subscription_until_date.is_some()
        || group
            .send_paid_messages_stars
            .is_some_and(|stars| stars != 0)
    {
        return Err(forbidden());
    }
    Ok(())
}

// Auxiliary chat vectors can repeat the target alongside other peers. Basic
// chats have a separate ID space, but forbidden channels and communities share
// the channel namespace and must not be filtered out as unrelated.
fn contains_verified_group(
    group: &tl::types::Channel,
    rows: &[tl::enums::Chat],
) -> Result<bool, SendFailure> {
    use tl::enums::Chat;

    let mut targets = rows.iter().filter(|row| match row {
        Chat::Channel(_)
        | Chat::ChannelForbidden(_)
        | Chat::Community(_)
        | Chat::CommunityForbidden(_) => row.id() == group.id,
        Chat::Empty(_) | Chat::Chat(_) | Chat::Forbidden(_) => false,
    });
    let Some(target) = targets.next() else {
        return Ok(false);
    };
    if targets.any(|row| row != target) {
        return Err(forbidden());
    }
    let (_, current) = ResolvedRecipient::personal_group(group.id, std::slice::from_ref(target))?;
    require_private(current)?;
    if current.access_hash != group.access_hash
        || current.date != group.date
        || current.creator != group.creator
        || current.admin_rights != group.admin_rights
        || current.default_banned_rights != group.default_banned_rights
    {
        return Err(forbidden());
    }
    Ok(true)
}

// Other rows can describe an inviter or promoter. Reject even one conflicting
// observation of the account, including a second row claiming to be self.
fn contains_verified_self(users: &[tl::enums::User], id: i64) -> Result<bool, SendFailure> {
    let mut found = false;
    for user in users {
        match user {
            tl::enums::User::User(row) if row.id == id || row.is_self => {
                if found || !personal_user(row, id) {
                    return Err(forbidden());
                }
                found = true;
            }
            tl::enums::User::Empty(row) if row.id == id => return Err(forbidden()),
            _ => {}
        }
    }
    Ok(found)
}

fn active_participant(
    member: &tl::enums::ChannelParticipant,
    group: &tl::types::Channel,
    id: i64,
) -> bool {
    use tl::enums::ChannelParticipant;

    // The channel row already excluded anonymous rights. Require the same
    // role and identical rights on the current participant.
    let ordinary = !group.creator && group.admin_rights.is_none();
    match member {
        ChannelParticipant::Participant(p) => {
            ordinary && p.user_id == id && p.date > 0 && p.subscription_until_date.is_none()
        }
        ChannelParticipant::ParticipantSelf(p) => {
            ordinary && p.user_id == id && p.date > 0 && p.subscription_until_date.is_none()
        }
        ChannelParticipant::Admin(p) => {
            !group.creator
                && p.is_self
                && p.user_id == id
                && p.date > 0
                && group.admin_rights.as_ref() == Some(&p.admin_rights)
        }
        ChannelParticipant::Creator(p) => {
            group.creator && p.user_id == id && group.admin_rights.as_ref() == Some(&p.admin_rights)
        }
        ChannelParticipant::Banned(_) | ChannelParticipant::Left(_) => false,
    }
}

async fn verify_private_self(
    reads: &impl PersonalReads,
    group: &tl::types::Channel,
    peer: PeerRef,
    me: &tl::types::User,
    deadline: SendDeadline,
) -> Result<(), SendFailure> {
    require_private(group)?;
    let full = reads.full_group(tl::functions::channels::GetFullChannel {
        channel: peer.into(),
    });
    let tl::enums::messages::ChatFull::Full(result) = deadline
        .run(
            SendStage::Resolve,
            read_with(ReadContext::PersonalGroup, full),
        )
        .await?;
    let tl::enums::ChatFull::ChannelFull(info) = result.full_chat else {
        return Err(forbidden());
    };
    if info.id != group.id
        || info.linked_chat_id.is_some()
        || info.blocked
        || info.location.is_some()
        || info
            .send_paid_messages_stars
            .is_some_and(|stars| stars != 0)
        || info.default_send_as.is_some_and(
            |default| !matches!(default, tl::enums::Peer::User(user) if user.user_id == me.id),
        )
    {
        return Err(forbidden());
    }
    if !contains_verified_group(group, &result.chats)? {
        return Err(forbidden());
    }
    // Full channel information need not include a user row for the caller.
    contains_verified_self(&result.users, me.id)?;

    let participant = reads.participant(tl::functions::channels::GetParticipant {
        channel: peer.into(),
        participant: tl::enums::InputPeer::PeerSelf,
    });
    let tl::enums::channels::ChannelParticipant::Participant(result) = deadline
        .run(
            SendStage::Resolve,
            read_with(ReadContext::PersonalGroup, participant),
        )
        .await?;
    contains_verified_group(group, &result.chats)?;
    if !contains_verified_self(&result.users, me.id)?
        || !active_participant(&result.participant, group, me.id)
    {
        return Err(forbidden());
    }
    Ok(())
}

pub(super) async fn send_personal_with<F, Fut>(
    reads: &impl PersonalReads,
    request: &PersonalGroupText,
    deadline: SendDeadline,
    timeouts: &TimeoutConfig,
    gate: &dyn DispatchGate,
    submit: F,
) -> Result<SentMessage, SendFailure>
where
    F: FnOnce(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, InvocationError>> + Send,
{
    let (recipient, private_group) = deadline
        .run_capped(
            SendStage::Resolve,
            timeouts.resolve_secs,
            verify_sender_and_group(reads, request, deadline),
        )
        .await?;
    let message = request.message();
    let mut reply_peers = None;
    let peers = &mut reply_peers;
    let targets = validate_targets_with(
        &recipient,
        &message.options,
        deadline,
        timeouts,
        |_| async { Ok(Vec::new()) },
        |id| async move {
            let page = super::raw_page::unpack_page(reads.parents(recipient.reference, id).await?);
            *peers = Some((page.chats, page.users));
            Ok(personal_reply(page.messages))
        },
    )
    .await?;
    if let Some(group) = private_group {
        let (chats, users) = reply_peers.ok_or_else(forbidden)?;
        contains_verified_group(&group, &chats)?;
        contains_verified_self(&users, request.sender().get())?;
    }
    let random_id = random_id()?;
    let mut body = prepare_text_request(message, &recipient, &targets, random_id);
    // Never modify the account's default persona. The mutation is explicit
    // even when Telegram offered a channel first.
    body.send_as = Some(tl::enums::InputPeer::PeerSelf);
    let expected = ExpectedSend {
        random_id,
        personal_sender: Some(request.sender()),
        recipient: recipient.identity,
        saved_messages: false,
        content_kind: ContentKind::Text,
        reply_to_message_id: message.options.reply_to_message_id,
        topic_id: None,
        message_link: None,
        media: None,
    };
    submit_maybe_gated(
        PreparedFinalSend {
            body: body.to_bytes(),
            expected,
        },
        deadline,
        Some(gate),
        submit,
    )
    .await
}

impl TelegramClient {
    pub(crate) async fn send_personal_gated(
        &self,
        request: &PersonalGroupText,
        deadline: SendDeadline,
        gate: &dyn DispatchGate,
    ) -> Result<SentMessage, SendFailure> {
        let operation = async {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(fixture) = &self.personal_send_fixture {
                return self
                    .send_fixture_personal(request, deadline, gate, fixture.as_ref())
                    .await;
            }
            let dc = self
                .session
                .home_dc_id()
                .map_err(|_| SendFailure::not_sent(SendFailureKind::Unavailable, None))?;
            send_personal_with(self, request, deadline, &self.timeouts, gate, |body| {
                self.send_adapter.submit(dc, body)
            })
            .await
        };
        // Keep large generated TL request futures off the stack of the
        // cancellation, dispatch and hosted completion futures above this call.
        stage_result(
            "personal_group_send",
            private_rpc(Box::pin(operation)).await,
        )
    }
}
