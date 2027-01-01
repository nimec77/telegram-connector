//! Stage-specific read classification and one-shot final mutation submission.

use super::send_receipt::{ExpectedSend, map_ack};
use crate::telegram::sending::{SendDeadline, SendStage};
use crate::telegram::types::sending::{SendFailure, SendFailureKind, SentMessage};
use grammers_client::tl::{self, Deserializable as _};
use grammers_mtsender::{InvocationError, SenderPoolHandle};
use std::future::Future;

pub(super) struct FinalSendAdapter {
    handle: SenderPoolHandle,
    #[cfg(test)]
    pub(super) fixture: Option<super::client_fixture::WireScript>,
}
impl FinalSendAdapter {
    pub(super) fn new(handle: SenderPoolHandle) -> Self {
        Self {
            handle,
            #[cfg(test)]
            fixture: None,
        }
    }
    pub(super) async fn submit(
        &self,
        dc_id: i32,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, InvocationError> {
        #[cfg(test)]
        if let Some(script) = &self.fixture {
            return script.reply(body);
        }
        self.handle.raw_invoke_in_dc(dc_id, body).await
    }
}

pub(super) struct PreparedFinalSend {
    pub body: Vec<u8>,
    pub expected: ExpectedSend,
}

pub(super) fn random_id() -> Result<i64, SendFailure> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|_| SendFailure::not_sent(SendFailureKind::InternalError, None))?;
    let id = i64::from_ne_bytes(bytes);
    if id == 0 {
        return Err(SendFailure::not_sent(SendFailureKind::InternalError, None));
    }
    Ok(id)
}

#[derive(Clone, Copy)]
pub(super) enum ReadContext {
    Recipient,
    PersonalGroup,
    ReplyTarget,
    TopicTarget,
}

pub(super) async fn read_with<T>(
    context: ReadContext,
    read: impl Future<Output = Result<T, InvocationError>>,
) -> Result<T, SendFailure> {
    read.await
        .map_err(|error| classify_read_error(error, context))
}

pub(super) fn classify_read_error(error: InvocationError, context: ReadContext) -> SendFailure {
    // Preparation has not dispatched a mutation. Transport/provider uncertainty
    // establishes unavailability, never absence or unknown delivery. Discard raw
    // error fields and sources after inspecting only the typed provider category.
    let InvocationError::Rpc(rpc) = error else {
        return SendFailure::not_sent(SendFailureKind::Unavailable, None);
    };
    let missing = match context {
        ReadContext::Recipient | ReadContext::PersonalGroup => SendFailureKind::RecipientNotFound,
        ReadContext::ReplyTarget | ReadContext::TopicTarget => SendFailureKind::InvalidReplyTarget,
    };
    let kind = match (rpc.code, rpc.name.as_str()) {
        (420, "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT") => {
            return SendFailure::not_sent(SendFailureKind::RateLimited, rpc.value.map(u64::from));
        }
        (
            401,
            "AUTH_KEY_UNREGISTERED" | "SESSION_REVOKED" | "SESSION_EXPIRED" | "USER_DEACTIVATED",
        ) => SendFailureKind::Unauthenticated,
        (
            400..=499,
            "USER_NOT_PARTICIPANT"
            | "CHAT_ADMIN_REQUIRED"
            | "CHAT_WRITE_FORBIDDEN"
            | "CHANNEL_PRIVATE"
            | "USER_BANNED_IN_CHANNEL"
            | "CHAT_SEND_PLAIN_FORBIDDEN",
        ) if matches!(context, ReadContext::PersonalGroup) => SendFailureKind::SendForbidden,
        (
            400..=499,
            "PEER_ID_INVALID"
            | "USER_ID_INVALID"
            | "CHAT_ID_INVALID"
            | "CHANNEL_INVALID"
            | "CHANNEL_PRIVATE"
            | "USERNAME_INVALID"
            | "USERNAME_NOT_OCCUPIED"
            | "INPUT_USER_DEACTIVATED",
        ) => missing,
        (
            400..=499,
            "REPLY_MESSAGE_ID_INVALID"
            | "REPLY_TO_INVALID"
            | "MSG_ID_INVALID"
            | "TOPIC_CLOSED"
            | "TOPIC_DELETED"
            | "TOPIC_ID_INVALID",
        ) if matches!(context, ReadContext::ReplyTarget | ReadContext::TopicTarget) => missing,
        _ => SendFailureKind::Unavailable,
    };
    SendFailure::not_sent(kind, None)
}

pub(super) async fn submit_final_with<F, Fut>(
    prepared: PreparedFinalSend,
    deadline: SendDeadline,
    submit: F,
) -> Result<SentMessage, SendFailure>
where
    F: FnOnce(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, InvocationError>>,
{
    if deadline.expired() {
        return Err(SendFailure::not_sent(SendFailureKind::Timeout, None));
    }
    // Dispatch boundary: the one-shot closure can enqueue a mutation. Every
    // ambiguous failure from this point onwards must preserve unknown delivery.
    let response = deadline
        .run(SendStage::FinalSend, async {
            submit(prepared.body).await.map_err(classify_final_error)
        })
        .await?;
    deadline
        .run(SendStage::Receipt, async {
            let updates =
                tl::enums::Updates::from_bytes(&response).map_err(|_| SendFailure::unknown())?;
            map_ack(updates, &prepared.expected)
        })
        .await
}

pub(super) fn classify_gated_error(error: InvocationError, expected: &ExpectedSend) -> SendFailure {
    if expected.personal_sender.is_some()
        && let InvocationError::Rpc(rpc) = &error
        && rpc.code == 400
        && rpc.name == "SEND_AS_PEER_INVALID"
    {
        return SendFailure::not_sent(SendFailureKind::SendForbidden, None);
    }
    classify_final_error(error)
}

pub(super) fn classify_final_error(error: InvocationError) -> SendFailure {
    let InvocationError::Rpc(rpc) = error else {
        return SendFailure::unknown();
    };
    // Match typed provider fields, never formatted errors. Unknown/provider-5xx
    // responses cannot establish that a prior mutation did not commit.
    let kind = match (rpc.code, rpc.name.as_str()) {
        (420, "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "SLOWMODE_WAIT") => {
            return SendFailure::not_sent(SendFailureKind::RateLimited, rpc.value.map(u64::from));
        }
        (
            401,
            "AUTH_KEY_UNREGISTERED" | "SESSION_REVOKED" | "SESSION_EXPIRED" | "USER_DEACTIVATED",
        ) => SendFailureKind::Unauthenticated,
        (
            400..=499,
            "CHAT_WRITE_FORBIDDEN"
            | "USER_IS_BLOCKED"
            | "YOU_BLOCKED_USER"
            | "CHAT_SEND_MEDIA_FORBIDDEN"
            | "CHAT_SEND_PHOTOS_FORBIDDEN"
            | "CHAT_SEND_AUDIOS_FORBIDDEN"
            | "CHAT_SEND_VOICES_FORBIDDEN"
            | "VOICE_MESSAGES_FORBIDDEN"
            | "CHAT_SEND_VIDEOS_FORBIDDEN"
            | "CHAT_SEND_PLAIN_FORBIDDEN"
            | "CHAT_RESTRICTED"
            | "CHANNEL_PRIVATE"
            | "USER_BANNED_IN_CHANNEL"
            | "CHAT_ADMIN_REQUIRED"
            | "ALLOW_PAYMENT_REQUIRED"
            | "PAYMENT_REQUIRED"
            | "PRIVACY_PREMIUM_REQUIRED"
            | "PREMIUM_ACCOUNT_REQUIRED"
            | "BROADCAST_FORBIDDEN",
        ) => SendFailureKind::SendForbidden,
        (
            400..=499,
            "REPLY_MESSAGE_ID_INVALID"
            | "TOPIC_CLOSED"
            | "TOPIC_DELETED"
            | "TOPIC_ID_INVALID"
            | "REPLY_TO_INVALID"
            | "MSG_ID_INVALID",
        ) => SendFailureKind::InvalidReplyTarget,
        (400..=499, "MESSAGE_EMPTY" | "MESSAGE_TOO_LONG" | "MEDIA_CAPTION_TOO_LONG") => {
            SendFailureKind::InvalidInput
        }
        (
            400,
            "DOCUMENT_INVALID"
            | "MEDIA_EMPTY"
            | "MEDIA_FILE_INVALID"
            | "MEDIA_INVALID"
            | "PHOTO_EXT_INVALID"
            | "PHOTO_INVALID_DIMENSIONS"
            | "VIDEO_CONTENT_TYPE_INVALID"
            | "INPUT_FILE_INVALID"
            | "FILE_PARTS_INVALID"
            | "FILE_PART_LENGTH_INVALID"
            | "MD5_CHECKSUM_INVALID",
        ) => SendFailureKind::UnsupportedMedia,
        _ => return SendFailure::unknown(),
    };
    SendFailure::not_sent(kind, None)
}

/// The pinned SenderPoolHandle future enqueues exactly once on its first poll
/// before awaiting its receipt channel. A synchronous first poll therefore
/// keeps enqueue inside the authorization decision without holding its lock
/// during an RPC. The receipt future immediately receives its real waker.
pub(super) async fn poll_gated<F>(
    mut future: std::pin::Pin<&mut F>,
    deadline: SendDeadline,
    gate: &dyn crate::telegram::sending::DispatchGate,
) -> Result<std::task::Poll<Result<Vec<u8>, InvocationError>>, SendFailure>
where
    F: Future<Output = Result<Vec<u8>, InvocationError>> + Send,
{
    let mut submitted = None;
    let result = deadline
        .run(SendStage::LocalPreparation, async {
            gate.submit(&mut || {
                if submitted.is_none() && !deadline.expired() {
                    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                    submitted = Some(future.as_mut().poll(&mut cx));
                }
            })
            .await
        })
        .await;
    match (result, submitted) {
        (Ok(()), Some(first)) => Ok(first),
        (Err(_), Some(_)) => Err(SendFailure::unknown()),
        (Err(error), None) => Err(error),
        (Ok(()), None) if deadline.expired() => {
            Err(SendFailure::not_sent(SendFailureKind::Timeout, None))
        }
        (Ok(()), None) => Err(SendFailure::not_sent(SendFailureKind::SendForbidden, None)),
    }
}

pub(super) async fn submit_maybe_gated<F, Fut>(
    prepared: PreparedFinalSend,
    deadline: SendDeadline,
    gate: Option<&dyn crate::telegram::sending::DispatchGate>,
    submit: F,
) -> Result<SentMessage, SendFailure>
where
    F: FnOnce(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, InvocationError>> + Send,
{
    let Some(gate) = gate else {
        return submit_final_with(prepared, deadline, submit).await;
    };
    let mut request = std::pin::pin!(submit(prepared.body));
    let first = poll_gated(request.as_mut(), deadline, gate).await?;
    let response = deadline
        .run(SendStage::FinalSend, async {
            let response = match first {
                std::task::Poll::Ready(result) => result,
                std::task::Poll::Pending => request.await,
            };
            response.map_err(|error| classify_gated_error(error, &prepared.expected))
        })
        .await?;
    deadline
        .run(SendStage::Receipt, async {
            let updates =
                tl::enums::Updates::from_bytes(&response).map_err(|_| SendFailure::unknown())?;
            map_ack(updates, &prepared.expected)
        })
        .await
}
