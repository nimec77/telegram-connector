//! Offline Telegram observations for exercising the hosted first-poll boundary.
use crate::telegram::client::TelegramClient;
use crate::telegram::client::send_personal::{
    PersonalReads, SenderLookup, lookup_senders, send_personal_with,
};
use crate::telegram::sending::{DispatchGate, SendDeadline};
use crate::telegram::types::sending::{
    PersonalGroupText, SendFailure, SendFailureKind, SentMessage,
};
use crate::test_helpers::{
    raw_tl_channel, raw_tl_channel_full, raw_tl_message_grouped, raw_tl_self_participant,
    raw_tl_user,
};
use grammers_client::tl::{self, Serializable as _};
use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::types::{PeerId, PeerRef};
use std::sync::Arc;

/// Pause before authorization and count the first poll of the synthetic mutation.
#[async_trait::async_trait]
pub trait PersonalSendFixture: Send + Sync {
    /// Simulate the private supergroup error at the sender lookup only.
    fn peer_invalid_at_lookup(&self) -> bool {
        false
    }
    /// Runs while the extra membership read is in flight.
    async fn reading_participant(&self) {}
    /// Runs after all target checks and before the API takes its transition lock.
    async fn before_gate(&self);
    /// Runs at the first SDK poll under the lock. Only the synchronous prefix
    /// executes before authorization releases the lock.
    ///
    /// # Errors
    /// Simulate a rate limit, revoked session, posting denial, invalid reply or lost acknowledgement.
    async fn submit(&self) -> Result<(), SendFailure>;
}

struct Script<'a> {
    request: &'a PersonalGroupText,
    gate: &'a dyn DispatchGate,
    fixture: &'a dyn PersonalSendFixture,
}

#[async_trait::async_trait]
impl DispatchGate for Script<'_> {
    async fn submit(&self, enqueue: &mut (dyn FnMut() + Send)) -> Result<(), SendFailure> {
        self.fixture.before_gate().await;
        self.gate.submit(enqueue).await
    }
}

impl Script<'_> {
    fn me(&self) -> tl::types::User {
        let mut user = raw_tl_user(self.request.sender().get(), None, None, None);
        user.is_self = true;
        user
    }

    fn channel(&self) -> tl::types::Channel {
        let mut group = raw_tl_channel(self.request.supergroup().get(), "Fixture", None);
        group.broadcast = false;
        group.megagroup = true;
        group.date = 1_700_000_000;
        group.access_hash = Some(123);
        group
    }
}

impl PersonalReads for Script<'_> {
    async fn users(&self) -> Result<Vec<tl::enums::User>, SendFailure> {
        Ok(vec![self.me().into()])
    }

    async fn group(&self, _: PeerId) -> Result<Vec<tl::enums::Chat>, SendFailure> {
        Ok(vec![self.channel().into()])
    }

    async fn identities(&self, peer: PeerRef) -> Result<SenderLookup, SendFailure> {
        if self.fixture.peer_invalid_at_lookup() {
            return lookup_senders(peer, async |_| {
                Err(InvocationError::Rpc(RpcError {
                    code: 400,
                    name: "PEER_ID_INVALID".into(),
                    value: None,
                    caused_by: None,
                }))
            })
            .await;
        }
        Ok(SenderLookup::Listed(vec![
            tl::types::SendAsPeer {
                premium_required: false,
                peer: tl::types::PeerUser {
                    user_id: self.request.sender().get(),
                }
                .into(),
            }
            .into(),
        ]))
    }

    async fn full_group(
        &self,
        _: tl::functions::channels::GetFullChannel,
    ) -> Result<tl::enums::messages::ChatFull, InvocationError> {
        Ok(tl::types::messages::ChatFull {
            full_chat: raw_tl_channel_full(self.request.supergroup().get()).into(),
            chats: vec![self.channel().into()],
            users: vec![],
        }
        .into())
    }

    async fn participant(
        &self,
        _: tl::functions::channels::GetParticipant,
    ) -> Result<tl::enums::channels::ChannelParticipant, InvocationError> {
        self.fixture.reading_participant().await;
        Ok(tl::types::channels::ChannelParticipant {
            participant: raw_tl_self_participant(self.request.sender().get()).into(),
            chats: vec![],
            users: vec![self.me().into()],
        }
        .into())
    }

    async fn parents(
        &self,
        _: PeerRef,
        id: i32,
    ) -> Result<tl::enums::messages::Messages, InvocationError> {
        let mut raw = raw_tl_message_grouped(id, 1_700_000_000, self.request.supergroup().get(), 1);
        if let tl::enums::Message::Message(m) = &mut raw {
            m.grouped_id = None;
            m.post = false;
        }
        Ok(tl::types::messages::Messages {
            messages: vec![raw],
            topics: vec![],
            chats: vec![self.channel().into()],
            users: vec![self.me().into()],
        }
        .into())
    }
}

async fn submit(fixture: &dyn PersonalSendFixture) -> Result<Vec<u8>, InvocationError> {
    if let Err(error) = fixture.submit().await {
        let (code, name) = match error.kind() {
            SendFailureKind::RateLimited => (420, "SLOWMODE_WAIT"),
            SendFailureKind::Unauthenticated => (401, "SESSION_REVOKED"),
            SendFailureKind::SendForbidden => (403, "CHAT_WRITE_FORBIDDEN"),
            SendFailureKind::InvalidReplyTarget => (400, "REPLY_TO_INVALID"),
            _ => return Ok(Vec::new()),
        };
        return Err(InvocationError::Rpc(RpcError {
            code,
            name: name.into(),
            value: error.retry_after_seconds().and_then(|n| n.try_into().ok()),
            caused_by: None,
        }));
    }
    let ack: tl::enums::Updates = tl::types::UpdateShortSentMessage {
        out: true,
        id: 813,
        date: 1_798_329_601,
        pts: 1,
        pts_count: 1,
        media: None,
        entities: None,
        ttl_period: None,
    }
    .into();
    Ok(ack.to_bytes())
}

impl TelegramClient {
    /// Substitute Telegram reads and the mutation for a stalled hosted account.
    pub fn set_personal_send_fixture(&mut self, fixture: Arc<dyn PersonalSendFixture>) {
        self.personal_send_fixture = Some(fixture);
    }

    pub(in crate::telegram::client) async fn send_fixture_personal(
        &self,
        request: &PersonalGroupText,
        deadline: SendDeadline,
        gate: &dyn DispatchGate,
        fixture: &dyn PersonalSendFixture,
    ) -> Result<SentMessage, SendFailure> {
        let script = Script {
            request,
            gate,
            fixture,
        };
        send_personal_with(&script, request, deadline, &self.timeouts, &script, |_| {
            submit(fixture)
        })
        .await
    }
}
