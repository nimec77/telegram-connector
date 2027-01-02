//! Public supergroup joins using the retained session and one gated mutation.

use super::{TelegramClient, ops_memberships, send_transport};
use crate::error::Error;
use crate::telegram::sending::{DispatchGate, SendDeadline, SendStage};
use crate::telegram::timeout::with_timeout;
use crate::telegram::types::Username;
use crate::telegram::types::sending::FailureDeliveryState;
use grammers_client::InvocationError;
use grammers_client::tl::{self, Deserializable as _, Serializable as _};
use grammers_session::Session as _;
use grammers_session::types::PeerRef;
use std::task::Poll;

/// Read-only outcome of checking a pinned public supergroup.
pub enum JoinCheck<'a> {
    /// The account already belongs to the group.
    Member,
    /// Eligibility or target identity could not be proven.
    Unavailable,
    /// A single use request for this account and target.
    Ready(PublicJoin<'a>),
}

/// A session-bound public join. Keep this short-lived and prepare again on
/// confirmation, comparing the displayed title and action before dispatch.
pub struct PublicJoin<'a> {
    client: &'a TelegramClient,
    target: PeerRef,
    title: String,
    requires_approval: bool,
}

/// Safe Telegram outcomes. No result grants permission to send messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use = "record the per-target outcome before any further action"]
pub enum JoinResult {
    /// Provider accepted the RPC. Confirm membership independently.
    Accepted,
    /// Provider reported membership. Confirm with a fresh read.
    AlreadyMember,
    /// Sent for administrator approval. Only positive membership resolves it.
    PendingApproval,
    /// The provider requires an unsupported manual step.
    Manual,
    /// Definitive refusal for this target.
    Refused,
    /// Stop work for at least this number of seconds.
    Flood(u64),
    /// The session lost authorization.
    Revoked,
    /// Possibly submitted. Reconcile with reads only.
    Unknown,
    /// The request never crossed the dispatch gate.
    NotSubmitted,
}

impl TelegramClient {
    /// Resolve a pinned public username and check membership in this session.
    /// The caller admits resolution first. The callback admits a single
    /// GetChannels read after resolution. Each read has a resolution timeout.
    ///
    /// # Errors
    /// Returns validation, admission, session, timeout and upstream failures.
    pub async fn prepare_public_join(
        &self,
        id: i64,
        username: &Username,
        admit_membership: impl AsyncFnOnce() -> Result<(), Error>,
    ) -> Result<JoinCheck<'_>, Error> {
        use tl::enums::messages::Chats;

        let peer = ops_memberships::supergroup_id(id, Some(username))?;
        let name = username.as_str();
        let resolved = match with_timeout(
            "resolve_group_username",
            self.timeouts.resolve_secs,
            async { Ok(self.resolve_group_name(name).await) },
        )
        .await?
        {
            Ok(row) => row,
            Err(error) => return unavailable(error),
        };
        let Ok((target, group)) = ops_memberships::verified_reference(peer, name, &resolved) else {
            return Ok(JoinCheck::Unavailable);
        };
        if !supported(group, name) {
            return Ok(JoinCheck::Unavailable);
        }
        admit_membership().await?;
        let rows = match with_timeout(
            "check_group_membership",
            self.timeouts.resolve_secs,
            async { Ok(self.read_group(target).await) },
        )
        .await?
        {
            Ok(Chats::Chats(r)) => r.chats,
            Ok(Chats::Slice(r)) if r.count == 1 => r.chats,
            Ok(Chats::Slice(_)) => return Ok(JoinCheck::Unavailable),
            Err(error) => return unavailable(error),
        };
        let Ok(current) = ops_memberships::matching_group(&rows, peer, Some(name)) else {
            return Ok(JoinCheck::Unavailable);
        };
        if !supported(current, name)
            || current.access_hash != Some(target.auth.hash())
            || current.join_request != group.join_request
            || current.title != group.title
        {
            return Ok(JoinCheck::Unavailable);
        }
        if !current.left {
            return Ok(JoinCheck::Member);
        }
        if !group.left {
            return Ok(JoinCheck::Unavailable);
        }
        Ok(JoinCheck::Ready(PublicJoin {
            client: self,
            target,
            title: current.title.clone(),
            requires_approval: current.join_request,
        }))
    }
}

fn unavailable<'a>(error: InvocationError) -> Result<JoinCheck<'a>, Error> {
    // Even USER_NOT_PARTICIPANT provides no current target or terms for a write.
    ops_memberships::classify(error, false).map(|_| JoinCheck::Unavailable)
}

fn supported(group: &tl::types::Channel, name: &str) -> bool {
    !group.restricted
        && !group.scam
        && !group.fake
        && !group.gigagroup
        && group.banned_rights.is_none()
        && group.subscription_until_date.is_none()
        && group.send_paid_messages_stars.is_none()
        && !(group.left && (group.creator || group.admin_rights.is_some()))
        && !group.title.trim().is_empty()
        && !group.title.chars().any(char::is_control)
        && !group
            .usernames
            .iter()
            .flatten()
            .any(|tl::enums::Username::Username(u)| {
                u.username.eq_ignore_ascii_case(name) && (!u.active || u.expired)
            })
}

impl PublicJoin<'_> {
    /// Untrusted display text from the verified group.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether joining sends an approval request to administrators.
    pub fn requires_approval(&self) -> bool {
        self.requires_approval
    }

    /// Submit once under the caller's durable policy gate and absolute deadline.
    /// Charge the mutation before enqueue. Never retry an uncertain result.
    pub async fn submit(self, deadline: SendDeadline, gate: &dyn DispatchGate) -> JoinResult {
        let Ok(cap) = SendDeadline::new(self.client.timeouts.send_secs) else {
            return JoinResult::NotSubmitted;
        };
        let deadline = SendDeadline::at(deadline.instant().min(cap.instant()));
        let Ok(dc) = self.client.session.home_dc_id() else {
            return JoinResult::NotSubmitted;
        };
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = &self.client.metadata_fixture {
            let Some(results) = &fixture.join_results else {
                return JoinResult::NotSubmitted;
            };
            return dispatch(deadline, gate, async {
                results
                    .lock()
                    .ok()
                    .and_then(|mut queue| queue.pop_front())
                    .unwrap_or(JoinResult::Unknown)
            })
            .await;
        }
        // Keep this a bare request. The vendored sender suppresses MTProto
        // retransmission by this constructor even on a rejected container.
        let body = tl::functions::channels::JoinChannel {
            channel: self.target.into(),
        }
        .to_bytes();
        dispatch(deadline, gate, async {
            match self.client.send_adapter.submit(dc, body).await {
                Ok(bytes) => receipt(&bytes),
                Err(error) => refusal(error),
            }
        })
        .await
    }
}

async fn dispatch(
    deadline: SendDeadline,
    gate: &dyn DispatchGate,
    request: impl Future<Output = JoinResult> + Send,
) -> JoinResult {
    let mut request = std::pin::pin!(request);
    let first = match send_transport::poll_gated(request.as_mut(), deadline, gate).await {
        Ok(first) => first,
        Err(error) if error.delivery_state() == FailureDeliveryState::NotSent => {
            return JoinResult::NotSubmitted;
        }
        Err(_) => return JoinResult::Unknown,
    };
    deadline
        .run(SendStage::FinalSend, async {
            Ok(match first {
                Poll::Ready(outcome) => outcome,
                Poll::Pending => request.await,
            })
        })
        .await
        .unwrap_or(JoinResult::Unknown)
}

fn receipt(bytes: &[u8]) -> JoinResult {
    use tl::enums::messages::ChatInviteJoinResult;
    let mut cursor = tl::Cursor::from_slice(bytes);
    match ChatInviteJoinResult::deserialize(&mut cursor) {
        Ok(ChatInviteJoinResult::Ok(_)) if cursor.pos() == bytes.len() => JoinResult::Accepted,
        Ok(ChatInviteJoinResult::WebView(_)) if cursor.pos() == bytes.len() => JoinResult::Manual,
        _ => JoinResult::Unknown,
    }
}

fn refusal(error: InvocationError) -> JoinResult {
    let InvocationError::Rpc(rpc) = error else {
        return JoinResult::Unknown;
    };
    match (rpc.code, rpc.name.as_str()) {
        (400, "INVITE_REQUEST_SENT") => JoinResult::PendingApproval,
        (400, "USER_ALREADY_PARTICIPANT") => JoinResult::AlreadyMember,
        (401, _) | (406, "AUTH_KEY_DUPLICATED") => JoinResult::Revoked,
        (420, _) => JoinResult::Flood(u64::from(rpc.value.unwrap_or(1).max(1))),
        (406, "CHANNEL_PRIVATE")
        | (
            400,
            "CHANNELS_TOO_MUCH"
            | "CHANNEL_INVALID"
            | "CHANNEL_MONOFORUM_UNSUPPORTED"
            | "CHANNEL_PRIVATE"
            | "CHAT_INVALID"
            | "USER_CHANNELS_TOO_MUCH"
            | "USERS_TOO_MUCH"
            | "USER_BANNED_IN_CHANNEL"
            | "CHAT_ADMIN_REQUIRED"
            | "PEER_ID_INVALID",
        ) => JoinResult::Refused,
        _ => JoinResult::Unknown,
    }
}

#[cfg(test)]
#[path = "tests/ops_joins.rs"]
mod tests;
