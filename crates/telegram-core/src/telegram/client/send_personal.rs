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
        Err(InvocationError::Rpc(rpc)) if rpc.code == 400 && rpc.name == "PEER_ID_INVALID" => {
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
    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<Vec<tl::enums::Message>, InvocationError>;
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

    async fn parents(
        &self,
        peer: PeerRef,
        id: i32,
    ) -> Result<Vec<tl::enums::Message>, InvocationError> {
        let response = self
            .client
            .invoke(&tl::functions::channels::GetMessages {
                channel: peer.into(),
                id: vec![tl::types::InputMessageId { id }.into()],
            })
            .await?;
        Ok(super::raw_page::unpack_page(response).messages)
    }
}

async fn verify_sender_and_group(
    reads: &impl PersonalReads,
    request: &PersonalGroupText,
    deadline: SendDeadline,
) -> Result<ResolvedRecipient, SendFailure> {
    let users = deadline.run(SendStage::Resolve, reads.users()).await?;
    let [tl::enums::User::User(me)] = users.as_slice() else {
        return Err(forbidden());
    };
    if !me.is_self || me.bot || me.min || me.deleted || me.id != request.sender().get() {
        return Err(forbidden());
    }
    let id = request.supergroup().get();
    let peer = PeerId::channel(id).ok_or_else(forbidden)?;
    let rows = deadline.run(SendStage::Resolve, reads.group(peer)).await?;
    let recipient = ResolvedRecipient::personal_group(id, &rows)?;
    let SenderLookup::Listed(peers) = deadline
        .run(SendStage::Resolve, reads.identities(recipient.reference))
        .await?
    else {
        return Err(forbidden());
    };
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
    Ok(recipient)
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
    let recipient = deadline
        .run_capped(
            SendStage::Resolve,
            timeouts.resolve_secs,
            verify_sender_and_group(reads, request, deadline),
        )
        .await?;
    let message = request.message();
    let targets = validate_targets_with(
        &recipient,
        &message.options,
        deadline,
        timeouts,
        |_| async { Ok(Vec::new()) },
        |id| async move {
            let parents = reads.parents(recipient.reference, id).await?;
            Ok(personal_reply(parents))
        },
    )
    .await?;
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
