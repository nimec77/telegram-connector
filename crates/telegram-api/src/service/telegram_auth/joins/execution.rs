//! Admission, live evidence and status reconciliation for public group joins.

use super::super::browser::Slot;
use super::super::{ApiError, ServiceState, owner};
use super::{Action, Intent, Selection, current, forbidden, ledger, unavailable};
use crate::contracts::groups::GroupRef;
use crate::identity::DIRECT_ISSUER;
use crate::service::accounts::ActiveAccount;
use crate::service::http_error::from_telegram;
use crate::service::registry::AccountLease;
use crate::service::{AccountGeneration, request_deadline};
use ledger::{Outcome, Snapshot, Spec};
use serde_json::{Value, json};
use telegram_core::error::Error;
use telegram_core::operations::OperationContext;
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::{JoinCheck, MembershipEvidence};
use telegram_core::telegram::types::Username;
use tokio::time::Instant;

mod worker;
pub(super) use worker::run;

type Lease = AccountLease<ActiveAccount>;

struct Target<'a> {
    id: i64,
    name: &'a Username,
}

fn target<'a>(state: &'a ServiceState, spec: &Spec, group: &str) -> Result<Target<'a>, ApiError> {
    let backend = state
        .direct()?
        .clients
        .get(&spec.client)
        .ok_or_else(forbidden)?;
    let Ok(GroupRef::Supergroup(id)) = group.parse() else {
        return Err(forbidden());
    };
    if !backend.join_groups.iter().any(|g| g == group) {
        return Err(forbidden());
    }
    Ok(Target {
        id,
        name: backend.group_usernames.get(group).ok_or_else(forbidden)?,
    })
}

async fn open(
    state: &ServiceState,
    spec: &Spec,
    generation: &AccountGeneration,
    deadline: Instant,
) -> Result<Lease, ApiError> {
    let hosted = state.hosted()?;
    ledger::cooldown(hosted, &spec.subject).await?;
    let context = OperationContext::new(deadline, hosted.cancellation.child_token());
    hosted
        .open_account(DIRECT_ISSUER, &spec.subject, generation, &context)
        .await
}

async fn observe<T>(
    state: &ServiceState,
    spec: &Spec,
    result: Result<T, ApiError>,
) -> Result<T, ApiError> {
    if let Err(error) = &result
        && let Some(seconds) = error.retry_after()
    {
        ledger::flood(state.hosted()?, &spec.subject, seconds).await?;
    }
    result
}

async fn identity(lease: &Lease, spec: &Spec) -> Result<(), ApiError> {
    if lease.cancellation().is_cancelled() || lease.revocation().is_cancelled() {
        return Err(forbidden());
    }
    lease.limiter().acquire(1).await.map_err(from_telegram)?;
    if !owner::verify_admitted_owner(lease, &spec.subject).await? {
        return Err(forbidden());
    }
    Ok(())
}

async fn check<'a>(lease: &'a Lease, target: &Target<'_>) -> Result<JoinCheck<'a>, ApiError> {
    if lease.cancellation().is_cancelled() || lease.revocation().is_cancelled() {
        return Err(forbidden());
    }
    lease.limiter().acquire(1).await.map_err(from_telegram)?;
    match lease
        .client()
        .client
        .prepare_public_join(target.id, target.name, async || {
            lease.limiter().acquire(1).await
        })
        .await
    {
        Ok(check) => Ok(check),
        Err(Error::TelegramApi(_) | Error::Timeout { .. }) => Ok(JoinCheck::Unavailable),
        Err(error) => Err(from_telegram(error)),
    }
}

async fn membership(lease: &Lease, target: &Target<'_>) -> Result<&'static str, ApiError> {
    if lease.cancellation().is_cancelled() || lease.revocation().is_cancelled() {
        return Err(forbidden());
    }
    lease.limiter().acquire(1).await.map_err(from_telegram)?;
    match lease
        .client()
        .client
        .supergroup_membership_evidence(target.id, Some(target.name), async || {
            lease.limiter().acquire(1).await
        })
        .await
    {
        Ok(MembershipEvidence::Member) => Ok("member"),
        Ok(MembershipEvidence::NotMember) => Ok("not_member"),
        Ok(_) | Err(Error::TelegramApi(_) | Error::Timeout { .. }) => Ok("unavailable"),
        Err(error) => Err(from_telegram(error)),
    }
}

pub(super) async fn preview(
    state: &ServiceState,
    slot: &Slot,
    intent: &Intent,
    generation: &AccountGeneration,
) -> Result<Vec<Selection>, ApiError> {
    let spec = &intent.spec;
    let lease = open(state, spec, generation, request_deadline()).await?;
    let work = async {
        identity(&lease, spec).await?;
        let mut groups = Vec::with_capacity(spec.groups.len());
        for group in &spec.groups {
            intent.check(slot)?;
            let target = target(state, spec, group)?;
            let (action, title) = match check(&lease, &target).await? {
                JoinCheck::Member => (Action::AlreadyMember, String::new()),
                JoinCheck::Unavailable => (Action::Unavailable, String::new()),
                JoinCheck::Ready(join) => {
                    let action = if join.requires_approval() {
                        Action::RequestApproval
                    } else {
                        Action::Join
                    };
                    (action, join.title().to_owned())
                }
            };
            groups.push(Selection {
                group_ref: group.clone(),
                username: target.name.as_str().to_owned(),
                action,
                title,
            });
        }
        identity(&lease, spec).await?;
        Ok(groups)
    };
    let result = tokio::select! {
        biased;
        _=slot.cancel.cancelled()=>Err(forbidden()),
        _=lease.cancellation().cancelled()=>Err(forbidden()),
        _=tokio::time::sleep_until(intent.expires)=>Err(super::conflict()),
        result=work=>result
    };
    observe(state, spec, result).await
}

// An unconfirmed or declined operation has no Telegram evidence to disclose.
// For completed operations recompute membership, never infer it from a receipt.
pub(super) async fn status(
    state: &ServiceState,
    spec: &Spec,
    mut snapshot: Snapshot,
) -> Result<Value, ApiError> {
    let hosted = state.hosted()?;
    let mut observations = vec!["not_checked"; snapshot.targets.len()];
    if snapshot.state == ledger::State::Finished {
        let generation = {
            let _guard = hosted.transition.lock().await;
            current(state, spec).await?
        };
        let lease = open(state, spec, &generation, request_deadline()).await?;
        let result = async {
            identity(&lease, spec).await?;
            for ((group, _), evidence) in snapshot.targets.iter().zip(&mut observations) {
                *evidence = membership(&lease, &target(state, spec, group)?).await?;
            }
            identity(&lease, spec).await
        }
        .await;
        observe(state, spec, result).await?;
    }
    let _guard = hosted.transition.lock().await;
    current(state, spec).await?;
    if snapshot.state == ledger::State::Finished {
        snapshot = ledger::load(hosted, spec).await?;
        for ((group, outcome), member) in snapshot.targets.iter_mut().zip(&observations) {
            if *member == "member"
                && matches!(outcome, Outcome::PendingApproval | Outcome::DeliveryUnknown)
            {
                ledger::record(hosted, spec, group, Outcome::Joined).await?;
                *outcome = Outcome::Joined;
            }
        }
    }
    let groups:Vec<_>=snapshot.targets.into_iter().zip(observations).map(|((group_ref,outcome),membership)|json!({ "group_ref":group_ref,"outcome":outcome,"membership":membership })).collect();
    Ok(
        json!({"operation_id":spec.operation_id,"state":snapshot.state,"expires_at":snapshot.expires_at,"groups":groups}),
    )
}
