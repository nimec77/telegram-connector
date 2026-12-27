//! Direct personal text sends and scoped operation recovery.

use super::authorization::ReadAccess;
use super::group_send_grants::effective_context;
use super::group_send_store::{self, GroupSendStore, Outcome, Owner, Reservation, StoreError};
use super::{ApiError, ServiceState, sends};
use crate::contracts::groups::GroupRef;
use crate::contracts::{
    ErrorCode, GroupSendError, GroupSendFailure, GroupSendReceipt, GroupSendRequest,
};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use telegram_core::operations::{CancellationToken, OperationContext};
use telegram_core::telegram::sending::DispatchGate;
use telegram_core::telegram::types::sending::{
    PersonalGroupText, SendFailure, SendFailureKind, SentMessage,
};
use telegram_core::telegram::types::{ChannelId, MessageId, UserId};
use tokio::time::Instant;

#[cfg(test)]
mod tests;

fn owner(access: &ReadAccess) -> Owner<'_> {
    let principal = access.identity.principal();
    Owner {
        issuer: principal.issuer(),
        subject: principal.subject(),
        client: access.identity.client_id(),
    }
}

fn ledger(access: &ReadAccess) -> Result<&GroupSendStore, ApiError> {
    access
        .hosted
        .group_sends
        .as_ref()
        .ok_or(ApiError::new(ErrorCode::Forbidden))
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        Self::new(match error {
            StoreError::Unavailable => ErrorCode::Unavailable,
            StoreError::Conflict => ErrorCode::Conflict,
            StoreError::Missing => ErrorCode::UnavailableResource,
            StoreError::Invalid => ErrorCode::InvalidRequest,
            StoreError::Full => ErrorCode::RateLimited,
        })
    }
}

fn validate(request: &GroupSendRequest) -> Result<PersonalGroupText, ApiError> {
    let invalid = || ApiError::new(ErrorCode::InvalidRequest);
    let Ok(GroupRef::Supergroup(id)) = request.group_ref.parse() else {
        return Err(invalid());
    };
    let sender = request
        .expected_telegram_user_id
        .parse::<i64>()
        .map_err(|_| invalid())?;
    if sender.to_string() != request.expected_telegram_user_id
        || !group_send_store::valid_operation_id(&request.operation_id)
        || !crate::identity::valid_label(&request.expected_generation)
    {
        return Err(invalid());
    }
    PersonalGroupText::try_new(
        UserId::new(sender).map_err(|_| invalid())?,
        ChannelId::new(id).map_err(|_| invalid())?,
        request
            .reply_to_message_id
            .map(|id| MessageId::new(id.into()))
            .transpose()
            .map_err(|_| invalid())?,
        request.text.clone(),
    )
    .map_err(|_| invalid())
}

// Called under the same transition lock at reservation and first poll.
async fn current_revision(
    access: &ReadAccess,
    request: &GroupSendRequest,
) -> Result<u64, ApiError> {
    let snapshot = effective_context(access).await?;
    if snapshot.generation != request.expected_generation
        || snapshot.telegram_user_id != request.expected_telegram_user_id
    {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    if !snapshot.group_refs.contains(&request.group_ref) {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    Ok(snapshot.revision)
}

pub(super) async fn lookup(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let access = ReadAccess::direct_group_send(&state, &headers).await?;
    let _transition = access.current().await?;
    let (group, outcome) = ledger(&access)?
        .lookup(owner(&access), access.generation.id(), &id)
        .await?;
    if !effective_context(&access)
        .await?
        .group_refs
        .contains(&group)
    {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    access.revalidate().await?;
    Ok(response(id, outcome))
}

pub(super) async fn post(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<GroupSendRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let access = ReadAccess::direct_group_send(&state, &headers).await?;
    let Json(request) = body.map_err(super::json_error)?;
    let personal = validate(&request)?;
    let permit = {
        let _transition = access.current().await?;
        let revision = current_revision(&access, &request).await?;
        let admit = || {
            if request.expected_revision != revision {
                return Err(StoreError::Conflict);
            }
            Arc::clone(&access.hosted.group_workers)
                .try_acquire_owned()
                .map_err(|_| StoreError::Full)
        };
        match ledger(&access)?
            .reserve(owner(&access), &request, admit)
            .await?
        {
            Reservation::New(permit) => permit,
            Reservation::Existing(outcome) => {
                access.revalidate().await?;
                return Ok(response(request.operation_id, outcome));
            }
        }
    };
    // Transfer the reservation synchronously. A dropped response cancels preparation.
    // Once enqueued the worker owns the acknowledgement, even after a disconnect.
    let abandoned = CancellationToken::new();
    let _disconnect = abandoned.clone().drop_guard();
    let worker = async move {
        let _permit = permit;
        complete(access, request, personal, abandoned).await
    };
    tokio::spawn(worker)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Unavailable))?
}

struct GroupSendGate<'a> {
    access: &'a ReadAccess,
    request: &'a GroupSendRequest,
    context: &'a OperationContext,
    abandoned: &'a CancellationToken,
    marking: &'a AtomicBool,
    submitted: &'a AtomicBool,
}

impl GroupSendGate<'_> {
    fn cancelled(&self) -> bool {
        self.abandoned.is_cancelled()
            || self.context.cancellation().is_cancelled()
            || self.access.hosted.cancellation.is_cancelled()
            || Instant::now() >= self.context.deadline()
            || crate::identity::unix_now()
                .map_or(true, |now| now >= self.access.identity.expires_at())
    }
}

#[async_trait::async_trait]
impl DispatchGate for GroupSendGate<'_> {
    async fn submit(&self, enqueue: &mut (dyn FnMut() + Send)) -> Result<(), SendFailure> {
        let denied = || SendFailure::not_sent(SendFailureKind::SendForbidden, None);
        let unavailable = || SendFailure::not_sent(SendFailureKind::Unavailable, None);
        let _transition = self.access.current().await.map_err(|_| denied())?;
        let revision = current_revision(self.access, self.request)
            .await
            .map_err(|_| denied())?;
        if revision != self.request.expected_revision || self.cancelled() {
            return Err(denied());
        }
        let ledger = ledger(self.access).map_err(|_| unavailable())?;
        self.marking.store(true, Ordering::Release);
        ledger
            .mark_dispatching(owner(self.access), self.request)
            .await
            .map_err(|_| unavailable())?;
        if self.cancelled() {
            return Err(SendFailure::unknown());
        }
        self.submitted.store(true, Ordering::Release);
        enqueue();
        Ok(())
    }
}

async fn complete(
    access: ReadAccess,
    request: GroupSendRequest,
    personal: PersonalGroupText,
    abandoned: CancellationToken,
) -> Result<Response, ApiError> {
    let deadline = access.opening_context().deadline();
    let marking = AtomicBool::new(false);
    let submitted = AtomicBool::new(false);
    let work = async {
        let lease = access.lease().await.map_err(|error| {
            let kind = match error.0 {
                ErrorCode::Timeout => SendFailureKind::Timeout,
                ErrorCode::RateLimited => SendFailureKind::SendCapacityReached,
                ErrorCode::UnavailableResource | ErrorCode::Forbidden => {
                    SendFailureKind::SendForbidden
                }
                ErrorCode::Unauthenticated => SendFailureKind::Unauthenticated,
                _ => SendFailureKind::Unavailable,
            };
            SendFailure::not_sent(kind, None)
        })?;
        let context = access.context(&lease);
        let gate = GroupSendGate {
            access: &access,
            request: &request,
            context: &context,
            abandoned: &abandoned,
            marking: &marking,
            submitted: &submitted,
        };
        lease
            .client()
            .operations
            .send_personal_group_text(
                &personal,
                &context,
                &gate,
                access.hosted.config.rate_limiting.send_message_cost,
            )
            .await
    };
    let disconnected_before_submission = async {
        abandoned.cancelled().await;
        if submitted.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
    };
    let result = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) =>
            Err(SendFailure::not_sent(SendFailureKind::Timeout, None)),
        _ = access.hosted.cancellation.cancelled() =>
            Err(SendFailure::not_sent(SendFailureKind::Unavailable, None)),
        _ = disconnected_before_submission =>
            Err(SendFailure::not_sent(SendFailureKind::SendForbidden, None)),
        result = work => result,
    };
    let outcome = match result {
        Ok(sent) => receipt(&request, sent),
        Err(error)
            if marking.load(Ordering::Acquire)
                && (!submitted.load(Ordering::Acquire)
                    || matches!(
                        error.kind(),
                        SendFailureKind::Timeout | SendFailureKind::Unavailable
                    )) =>
        {
            Outcome::Unknown
        }
        Err(error) => failure(error),
    };
    // The service may stop waiting earlier under its existing drain deadline.
    // A process exit leaves the durable marker for conservative startup recovery.
    let finish = ledger(&access)?.finish(owner(&access), &request, &outcome);
    let outcome = tokio::time::timeout_at(deadline + Duration::from_secs(30), finish)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Unavailable))??;
    if submitted.load(Ordering::Acquire) {
        // Revocation cannot undo a submission. Keep the evidence, but only
        // disclose it to a caller who can still access this group.
        let _transition = access.current().await?;
        if !effective_context(&access)
            .await?
            .group_refs
            .contains(&request.group_ref)
        {
            return Err(ApiError::new(ErrorCode::Forbidden));
        }
        access.revalidate().await?;
    }
    Ok(response(request.operation_id, outcome))
}

fn receipt(request: &GroupSendRequest, sent: SentMessage) -> Outcome {
    let Some(message_id) = sent.message_id.as_i32() else {
        return Outcome::Unknown;
    };
    Outcome::Sent(GroupSendReceipt {
        operation_id: request.operation_id.clone(),
        delivery: "sent".into(),
        group_ref: request.group_ref.clone(),
        message_id,
        reply_to_message_id: request.reply_to_message_id,
        date: sent.date.to_rfc3339_seconds(),
    })
}

fn failure(error: SendFailure) -> Outcome {
    if error.kind() == SendFailureKind::DeliveryUnknown {
        return Outcome::Unknown;
    }
    Outcome::NotSent {
        code: error.kind().as_str().into(),
        status: sends::failure_status(error.kind()).as_u16(),
        retryable: error.retryable(),
        retry_after_seconds: error.retry_after_seconds(),
    }
}

fn response(id: String, outcome: Outcome) -> Response {
    let (status, body, retry) = match outcome {
        Outcome::Sent(receipt) => return Json(receipt).into_response(),
        Outcome::Pending => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"operation_id":id,"delivery":"pending"})).into_response(),
            Some(1),
        ),
        Outcome::Unknown => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(GroupSendError {
                operation_id: id,
                error: GroupSendFailure {
                    code: "delivery_unknown".into(),
                    delivery: "unknown".into(),
                    retryable: false,
                    retry_after_seconds: None,
                },
            })
            .into_response(),
            None,
        ),
        Outcome::NotSent {
            status,
            code,
            retryable,
            retry_after_seconds,
        } => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            Json(GroupSendError {
                operation_id: id,
                error: GroupSendFailure {
                    code,
                    delivery: "not_sent".into(),
                    retryable,
                    retry_after_seconds,
                },
            })
            .into_response(),
            retry_after_seconds,
        ),
    };
    let mut result = (status, body).into_response();
    if let Some(seconds) = retry {
        result
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    result
}
