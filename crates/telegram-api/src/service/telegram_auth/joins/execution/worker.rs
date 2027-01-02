//! One owner decision, with a durable boundary for every selected target.

use super::{
    Action, ApiError, Intent, JoinCheck, Lease, Outcome, Selection, ServiceState, Slot, check,
    forbidden, identity, ledger, membership, open, target, unavailable,
};
use crate::service::AccountGeneration;
use crate::service::http_error::from_telegram;
use std::sync::Arc;
use std::time::Duration;
use telegram_core::operations::CancellationToken;
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::JoinResult;
use telegram_core::telegram::sending::{DispatchGate, SendDeadline};
use telegram_core::telegram::types::sending::{SendFailure, SendFailureKind};
use tokio::time::Instant;

struct Worker {
    state: Arc<ServiceState>,
    slot: Arc<Slot>,
    intent: Arc<Intent>,
    deadline: Instant,
    abandoned: CancellationToken,
}

struct Gate<'a> {
    worker: &'a Worker,
    lease: &'a Lease,
    group: &'a str,
}

impl Gate<'_> {
    fn stopped(&self) -> bool {
        let w = self.worker;
        w.abandoned.is_cancelled()
            || Instant::now() >= w.deadline
            || self.lease.cancellation().is_cancelled()
            || self.lease.revocation().is_cancelled()
            || w.intent.check(&w.slot).is_err()
    }
}

#[async_trait::async_trait]
impl DispatchGate for Gate<'_> {
    async fn submit(&self, enqueue: &mut (dyn FnMut() + Send)) -> Result<(), SendFailure> {
        let denied = || SendFailure::not_sent(SendFailureKind::SendForbidden, None);
        let w = self.worker;
        let hosted = w.state.hosted().map_err(|_| denied())?;
        let _guard = hosted.transition.lock().await;
        w.intent
            .authorize(&w.state, &w.slot)
            .await
            .map_err(|_| denied())?;
        if self.stopped() {
            return Err(denied());
        }
        ledger::dispatch(hosted, &w.intent.spec, self.group)
            .await
            .map_err(|_| denied())?;
        #[cfg(test)]
        if w.state
            .direct()
            .and_then(|d| d.memory())
            .map_err(|_| denied())?
            .stop_join_after_mark
        {
            w.abandoned.cancel();
        }
        // There must be no yield between the last cancellation check and enqueue.
        // If marking succeeded but the request dies here, recovery is conservative.
        if self.stopped() || hosted.cancellation.is_cancelled() {
            return Err(denied());
        }
        enqueue();
        Ok(())
    }
}

impl Worker {
    async fn allowed(&self) -> Result<(), ApiError> {
        let hosted = self.state.hosted()?;
        let _guard = hosted.transition.lock().await;
        self.intent.authorize(&self.state, &self.slot).await?;
        ledger::cooldown(hosted, &self.intent.spec.subject).await?;
        if self.abandoned.is_cancelled() || Instant::now() >= self.deadline {
            return Err(forbidden());
        }
        Ok(())
    }

    async fn one(
        &self,
        lease: &Lease,
        selected: &Selection,
        unsubmitted: &mut Option<String>,
    ) -> Result<(), ApiError> {
        let spec = &self.intent.spec;
        let group = &selected.group_ref;
        let hosted = self.state.hosted()?;
        let record = async |outcome| ledger::record(hosted, spec, group, outcome).await;
        self.allowed().await?;
        let target = target(&self.state, spec, group)?;
        // A target that was never offered for consent cannot become actionable.
        if !selected.actionable() {
            return record(if selected.action == Action::AlreadyMember {
                Outcome::AlreadyMember
            } else {
                Outcome::Unavailable
            })
            .await;
        }
        identity(lease, spec).await?;
        let ready = match check(lease, &target).await? {
            JoinCheck::Ready(join) => join,
            JoinCheck::Member => return record(Outcome::AlreadyMember).await,
            JoinCheck::Unavailable => return record(Outcome::Unavailable).await,
        };
        if ready.requires_approval() != (selected.action == Action::RequestApproval)
            || ready.title() != selected.title
            || target.name.as_str() != selected.username
        {
            return record(Outcome::Unavailable).await;
        }
        identity(lease, spec).await?;
        lease.limiter().acquire(1).await.map_err(from_telegram)?;
        let gate = Gate {
            worker: self,
            lease,
            group,
        };
        let result = ready.submit(SendDeadline::at(self.deadline), &gate).await;
        match result {
            JoinResult::NotSubmitted => {
                // Only the sender can establish that it never polled the
                // mutation. Losing this proof on a crash remains uncertain.
                *unsubmitted = Some(group.clone());
                return Err(forbidden());
            }
            JoinResult::Manual => return record(Outcome::ManualRequired).await,
            JoinResult::Refused => return record(Outcome::Refused).await,
            JoinResult::Revoked => {
                record(Outcome::Refused).await?;
                return Err(forbidden());
            }
            JoinResult::Flood(seconds) => {
                ledger::record_flood(hosted, spec, group, seconds).await?;
                return Err(ApiError::rate_limited(seconds));
            }
            JoinResult::Unknown => {
                record(Outcome::DeliveryUnknown).await?;
                return Err(unavailable());
            }
            JoinResult::PendingApproval => record(Outcome::PendingApproval).await?,
            JoinResult::Accepted | JoinResult::AlreadyMember => {}
        }
        self.allowed().await?;
        let member = membership(lease, &target).await?;
        identity(lease, spec).await?;
        let _guard = hosted.transition.lock().await;
        self.intent.authorize(&self.state, &self.slot).await?;
        if member == "member" {
            record(if result == JoinResult::AlreadyMember {
                Outcome::AlreadyMember
            } else {
                Outcome::Joined
            })
            .await?;
        } else if result != JoinResult::PendingApproval {
            record(Outcome::DeliveryUnknown).await?;
        }
        Ok(())
    }

    async fn drive(
        &self,
        generation: &AccountGeneration,
        groups: Vec<Selection>,
        unsubmitted: &mut Option<String>,
    ) -> Result<(), ApiError> {
        let spec = &self.intent.spec;
        self.allowed().await?;
        let lease = open(&self.state, spec, generation, self.deadline).await?;
        for group in groups {
            if let Err(error) = self.one(&lease, &group, unsubmitted).await {
                if let Some(seconds) = error.retry_after() {
                    ledger::flood(self.state.hosted()?, &spec.subject, seconds).await?;
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

// A disconnected browser prevents further submissions. An already enqueued
// request still has a bounded chance to persist its receipt before recovery.
pub(in crate::service::telegram_auth::joins) async fn run(
    state: Arc<ServiceState>,
    slot: Arc<Slot>,
    intent: Arc<Intent>,
    generation: AccountGeneration,
    groups: Vec<Selection>,
    deadline: Instant,
    abandoned: CancellationToken,
) -> Result<(), ApiError> {
    let deadline = deadline.min(intent.expires).min(slot.expires);
    let worker = Worker {
        state,
        slot,
        intent,
        deadline,
        abandoned,
    };
    let mut unsubmitted = None;
    let result = tokio::time::timeout_at(
        deadline,
        worker.drive(&generation, groups, &mut unsubmitted),
    )
    .await;
    let hosted = worker.state.hosted()?;
    let finish = async {
        match unsubmitted {
            Some(group) => ledger::finish_unsubmitted(hosted, &worker.intent.spec, &group).await,
            None => ledger::finish(hosted, &worker.intent.spec).await,
        }
    };
    tokio::time::timeout(Duration::from_secs(5), finish)
        .await
        .map_err(|_| unavailable())??;
    result.map_err(|_| ApiError::new(crate::contracts::ErrorCode::Timeout))?
}
