//! One durable join intent per operation. Callers revalidate the current
//! connection and policy under the account transition lock before acting.
//! No credential or browser confirmation is persisted here.

mod storage;

use super::{ApiError, Hosted, conflict, invalid};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::service::group_send_store;
use serde::{Deserialize, Serialize};
pub(in crate::service) use storage::prepare;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    pub client: String,
    pub subject: String,
    pub generation: String,
    pub operation_id: String,
    pub binding: Vec<u8>,
    pub policy: Vec<u8>,
    pub fingerprint: Vec<u8>,
    pub groups: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Awaiting,
    Approved,
    Declined,
    Expired,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    NotAttempted,
    Dispatching,
    Joined,
    AlreadyMember,
    PendingApproval,
    ManualRequired,
    Unavailable,
    Refused,
    DeliveryUnknown,
    RateLimited,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub state: State,
    pub expires_at: u64,
    pub targets: Vec<(String, Outcome)>,
}

const VALIDITY: u64 = 300;
const RETENTION: u64 = 86_400;

fn missing() -> ApiError {
    ApiError::new(ErrorCode::UnavailableResource)
}

impl Spec {
    fn valid(&self) -> bool {
        !self.client.is_empty()
            && self
                .subject
                .parse::<i64>()
                .is_ok_and(|id| id > 0 && id.to_string() == self.subject)
            && self.generation.len() == 32
            && self
                .generation
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && group_send_store::valid_operation_id(&self.operation_id)
            && self.binding.len() == 32
            && self.policy.len() == 32
            && self.fingerprint.len() == 32
            && (1..=20).contains(&self.groups.len())
            && self.groups.iter().enumerate().all(|(i, g)| {
                matches!(g.parse(), Ok(GroupRef::Supergroup(_))) && !self.groups[..i].contains(g)
            })
    }

    fn fresh(&self, now: u64) -> bool {
        self.operation_id
            .split_once('-')
            .and_then(|(time, _)| time.parse::<u64>().ok())
            .is_some_and(|time| (now.saturating_sub(120)..=now + 30).contains(&time))
    }

    fn status_only(&self) -> bool {
        self.groups.is_empty() && self.fingerprint.is_empty()
    }

    fn matches(&self, other: &Self) -> bool {
        self.client == other.client
            && self.subject == other.subject
            && self.generation == other.generation
            && self.binding == other.binding
            && self.operation_id == other.operation_id
            && self.policy == other.policy
            && (other.status_only()
                || (self.groups == other.groups && self.fingerprint == other.fingerprint))
    }
}

impl Outcome {
    fn unresolved(self) -> bool {
        matches!(self, Self::PendingApproval | Self::DeliveryUnknown)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    spec: Spec,
    snapshot: Snapshot,
    retain_until: Option<u64>,
    // A later save (including restart recovery) must preserve the full window
    // for reading this receipt after a temporary account-wide suspension.
    #[serde(default)]
    wait_until: u64,
}

impl Entry {
    fn new(spec: &Spec, now: u64) -> Self {
        Self {
            spec: spec.clone(),
            snapshot: Snapshot {
                state: State::Awaiting,
                expires_at: now + VALIDITY,
                targets: spec
                    .groups
                    .iter()
                    .map(|g| (g.clone(), Outcome::NotAttempted))
                    .collect(),
            },
            retain_until: Some(now + VALIDITY + RETENTION),
            wait_until: 0,
        }
    }

    fn valid(&self) -> bool {
        let snapshot = &self.snapshot;
        let created = snapshot.expires_at.saturating_sub(VALIDITY);
        self.spec.valid()
            && created > 0
            && created <= i64::MAX as u64
            && self.spec.fresh(created)
            && snapshot
                .targets
                .iter()
                .map(|(group, _)| group)
                .eq(&self.spec.groups)
            && snapshot
                .targets
                .iter()
                .all(|(_, outcome)| match snapshot.state {
                    State::Awaiting | State::Declined | State::Expired => {
                        *outcome == Outcome::NotAttempted
                    }
                    State::Approved => true,
                    State::Finished => *outcome != Outcome::Dispatching,
                })
            && self.can_expire() == self.retain_until.is_some()
            && self.wait_until <= i64::MAX as u64
            && self
                .retain_until
                .is_none_or(|until| until >= self.deadline(created))
    }

    fn can_expire(&self) -> bool {
        !self
            .snapshot
            .targets
            .iter()
            .any(|(_, outcome)| *outcome == Outcome::Dispatching || outcome.unresolved())
    }

    fn overlaps(&self, spec: &Spec) -> bool {
        self.snapshot.targets.iter().any(|(group, outcome)| {
            (matches!(self.snapshot.state, State::Awaiting | State::Approved)
                || outcome.unresolved())
                && spec.groups.contains(group)
        })
    }

    // Restart loses every one-time confirmation and all in-flight workers.
    // During service, the same recovery applies at the hard expiry boundary.
    fn settle(&mut self, now: u64, restart: bool) -> bool {
        if restart || self.snapshot.expires_at <= now {
            match self.snapshot.state {
                State::Awaiting => self.snapshot.state = State::Expired,
                State::Approved => self.finish(),
                _ => return false,
            }
            self.retain(now.min(self.snapshot.expires_at));
            return true;
        }
        false
    }

    fn retain(&mut self, now: u64) {
        // Unopened and abandoned intents age out without a status poll. At
        // dispatch, clear the deadline in the very same commit as the marker.
        self.retain_until = self.can_expire().then(|| {
            let settled = match self.snapshot.state {
                State::Awaiting | State::Approved => self.snapshot.expires_at,
                _ => now,
            };
            self.deadline(settled)
        });
    }

    fn deadline(&self, settled: u64) -> u64 {
        (settled.max(self.wait_until) + RETENTION).min(i64::MAX as u64)
    }

    fn extend_wait(&mut self, until: u64) -> bool {
        if until <= self.wait_until {
            return false;
        }
        self.wait_until = until;
        self.retain_until = self.retain_until.map(|old| old.max(self.deadline(0)));
        true
    }

    fn finish(&mut self) {
        self.snapshot.state = State::Finished;
        for (_, outcome) in &mut self.snapshot.targets {
            if *outcome == Outcome::Dispatching {
                *outcome = Outcome::DeliveryUnknown;
            }
        }
    }

    fn target(&mut self, group: &str) -> Result<&mut Outcome, ApiError> {
        self.snapshot
            .targets
            .iter_mut()
            .find(|(g, _)| g == group)
            .map(|(_, outcome)| outcome)
            .ok_or_else(conflict)
    }

    fn apply(&mut self, action: Action<'_>, status_only: bool, now: u64) -> Result<(), ApiError> {
        let active = self.snapshot.state == State::Approved;
        let fresh = self.snapshot.expires_at > now;
        match action {
            Action::Read => return Ok(()),
            Action::Decide(approve)
                if !status_only && fresh && self.snapshot.state == State::Awaiting =>
            {
                self.snapshot.state = if approve {
                    State::Approved
                } else {
                    State::Declined
                };
            }
            Action::Dispatch(group) if !status_only && active && fresh => {
                if self
                    .snapshot
                    .targets
                    .iter()
                    .any(|(_, o)| *o == Outcome::Dispatching)
                {
                    return Err(conflict());
                }
                let target = self.target(group)?;
                if *target != Outcome::NotAttempted {
                    return Err(conflict());
                }
                *target = Outcome::Dispatching;
            }
            Action::Record(group, outcome, _) => {
                let target = self.target(group)?;
                // No inferred negative, rejection or fresh request can clear
                // uncertainty. Only an authoritative positive can reconcile it.
                let allowed = match *target {
                    Outcome::PendingApproval | Outcome::DeliveryUnknown => {
                        outcome == Outcome::Joined
                    }
                    Outcome::NotAttempted if !status_only && active && fresh => matches!(
                        outcome,
                        Outcome::AlreadyMember
                            | Outcome::Unavailable
                            | Outcome::ManualRequired
                            | Outcome::Refused
                            | Outcome::RateLimited
                    ),
                    Outcome::Dispatching if !status_only && active => {
                        !matches!(outcome, Outcome::NotAttempted | Outcome::Dispatching)
                    }
                    _ => false,
                };
                if !allowed {
                    return Err(conflict());
                }
                *target = outcome;
            }
            Action::Finish if !status_only && active => self.finish(),
            Action::FinishUnsubmitted(group) if !status_only && active => {
                if self
                    .snapshot
                    .targets
                    .iter()
                    .any(|(other, outcome)| other != group && *outcome == Outcome::Dispatching)
                {
                    return Err(conflict());
                }
                let target = self.target(group)?;
                if !matches!(target, Outcome::Dispatching | Outcome::NotAttempted) {
                    return Err(conflict());
                }
                *target = Outcome::NotAttempted;
                self.finish();
            }
            _ => return Err(conflict()),
        }
        self.retain(now);
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Read,
    Decide(bool),
    Dispatch(&'a str),
    Record(&'a str, Outcome, Option<u64>),
    Finish,
    FinishUnsubmitted(&'a str),
}

pub(super) async fn create(hosted: &Hosted, spec: &Spec) -> Result<Snapshot, ApiError> {
    if !spec.valid() {
        return Err(invalid());
    }
    let db = hosted.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await?;
    storage::admit(&tx, spec, now).await?;
    let entry = Entry::new(spec, now);
    storage::save(&tx, &entry).await?;
    storage::commit(tx).await?;
    Ok(entry.snapshot)
}

async fn change(hosted: &Hosted, spec: &Spec, action: Action<'_>) -> Result<Snapshot, ApiError> {
    let db = hosted.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await?;
    let mut entry = storage::lookup(&tx, spec, now).await?;
    if matches!(action, Action::Dispatch(_) | Action::Decide(true)) {
        storage::check_wait(&tx, &spec.subject, now).await?;
    }
    entry.apply(action, spec.status_only(), now)?;
    if entry.settle(now, false) || !matches!(action, Action::Read) {
        storage::save(&tx, &entry).await?;
    }
    if let Action::Record(_, _, Some(seconds)) = action {
        storage::set_wait(&tx, &spec.subject, now, seconds).await?;
    }
    storage::commit(tx).await?;
    Ok(entry.snapshot)
}

pub(super) async fn load(hosted: &Hosted, spec: &Spec) -> Result<Snapshot, ApiError> {
    change(hosted, spec, Action::Read).await
}

pub(super) async fn decide(hosted: &Hosted, spec: &Spec, approve: bool) -> Result<(), ApiError> {
    change(hosted, spec, Action::Decide(approve))
        .await
        .map(drop)
}

pub(super) async fn dispatch(hosted: &Hosted, spec: &Spec, group: &str) -> Result<(), ApiError> {
    change(hosted, spec, Action::Dispatch(group))
        .await
        .map(drop)
}

pub(super) async fn record(
    hosted: &Hosted,
    spec: &Spec,
    group: &str,
    outcome: Outcome,
) -> Result<(), ApiError> {
    if outcome == Outcome::RateLimited {
        return Err(conflict());
    }
    change(hosted, spec, Action::Record(group, outcome, None))
        .await
        .map(drop)
}

pub(super) async fn record_flood(
    hosted: &Hosted,
    spec: &Spec,
    group: &str,
    seconds: u64,
) -> Result<(), ApiError> {
    change(
        hosted,
        spec,
        Action::Record(group, Outcome::RateLimited, Some(seconds)),
    )
    .await
    .map(drop)
}

pub(super) async fn finish(hosted: &Hosted, spec: &Spec) -> Result<(), ApiError> {
    change(hosted, spec, Action::Finish).await.map(drop)
}

/// Only for a transport that positively refused enqueue. Timeout, cancellation
/// and crashes must go through conservative recovery instead.
pub(super) async fn finish_unsubmitted(
    hosted: &Hosted,
    spec: &Spec,
    group: &str,
) -> Result<(), ApiError> {
    change(hosted, spec, Action::FinishUnsubmitted(group))
        .await
        .map(drop)
}

pub(super) async fn cooldown(hosted: &Hosted, subject: &str) -> Result<(), ApiError> {
    let db = hosted.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await?;
    storage::check_wait(&tx, subject, now).await?;
    storage::commit(tx).await?;
    Ok(())
}

pub(super) async fn flood(hosted: &Hosted, subject: &str, seconds: u64) -> Result<(), ApiError> {
    let db = hosted.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await?;
    storage::set_wait(&tx, subject, now, seconds).await?;
    storage::commit(tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
