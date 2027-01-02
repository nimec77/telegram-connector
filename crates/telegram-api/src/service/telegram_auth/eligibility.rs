//! Read-only advice for a confidential backend before starting writer consent.

use super::{
    ApiError, Direct, Hosted, ServiceState, forbidden, invalid, owner, tokens, transactions,
};
use crate::contracts::ErrorCode;
use crate::contracts::groups::GroupRef;
use crate::contracts::telegram_auth::{
    EligibilityRequest, EligibilityStatus, GroupMemberships, JoinAction, Membership,
    MembershipReason, MembershipRow, MembershipStatus, WriterEligibility,
};
use crate::identity::DIRECT_ISSUER;
use crate::service::accounts::{ActiveAccount, positive_channel_id};
use crate::service::diagnostics::{
    self, CheckOutcome, CheckStage, DiscoveryPath, DiscoveryRow, GroupDiscovery,
};
use crate::service::group_discovery::ProbeTokens;
use crate::service::http_error::from_telegram;
use crate::service::registry::AccountLease;
use crate::service::{AccountGeneration, json_error, request_deadline};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::HeaderMap;
use std::sync::Arc;
use telegram_core::error::Error;
use telegram_core::operations::OperationContext;
use telegram_core::rate_limiter::{RateLimiter, RateLimiterTrait as _};
use telegram_core::telegram::client::{
    DiscoveryTrace, FolderStop, GroupMembership, ListCoverage, MembershipEvidence,
};
use telegram_core::telegram::types::Username;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Aggregate,
    PerGroup,
    JoinedList,
}

#[derive(PartialEq, Eq)]
struct Target<'a> {
    name: &'a str,
    id: i64,
    username: Option<&'a Username>,
    discover: bool,
    list_allowed: bool,
    diagnostics: bool,
}

// Carry details alongside the observations. Any failed closing check drops
// both before the process-wide diagnostics queue can see them.
struct Observations {
    rows: Vec<MembershipRow>,
    discovery: Option<GroupDiscovery>,
    joined_list: Option<ListCoverage>,
}

fn candidates<'a>(
    hosted: &'a Hosted,
    direct: &'a Direct,
    client: &str,
) -> Result<Vec<Target<'a>>, ApiError> {
    let config = &hosted.config;
    let backend = direct.clients.get(client).ok_or_else(forbidden)?;
    if !config.registered_clients.contains(client) || !config.writer_enabled(client) {
        return Err(forbidden());
    }
    let mut groups = Vec::new();
    for name in &config.group_text_clients[client] {
        if config.group_send_allowed(client, name) {
            let Ok(GroupRef::Supergroup(id)) = name.parse() else {
                return Err(ApiError::new(ErrorCode::Unavailable));
            };
            let username = backend.group_usernames.get(name);
            groups.push(Target {
                name,
                id,
                username,
                discover: backend.membership_dialog_discovery && username.is_none(),
                list_allowed: backend.membership_joined_groups,
                diagnostics: backend.membership_discovery_diagnostics,
            });
        }
    }
    groups.sort_unstable_by_key(|group| group.name);
    Ok(groups)
}

pub(super) async fn check(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<EligibilityRequest>, JsonRejection>,
) -> Result<Json<WriterEligibility>, ApiError> {
    let response = lookup(&state, headers, body, View::Aggregate).await?;
    let group_refs: Vec<_> = response
        .groups
        .into_iter()
        .filter(|row| row.membership == Membership::Member)
        .map(|row| row.group_ref)
        .collect();
    let status = match (response.status, group_refs.is_empty(), response.complete) {
        (MembershipStatus::ConnectionRequired, ..) => EligibilityStatus::ConnectionRequired,
        (_, false, _) => EligibilityStatus::Eligible,
        (_, true, true) => EligibilityStatus::None,
        (_, true, false) => EligibilityStatus::Unknown,
    };
    Ok(Json(WriterEligibility {
        status,
        group_refs,
        complete: response.complete,
    }))
}

pub(super) async fn memberships(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    body: Result<Json<EligibilityRequest>, JsonRejection>,
) -> Result<Json<GroupMemberships>, ApiError> {
    lookup(&state, headers, body, View::PerGroup)
        .await
        .map(Json)
}

async fn lookup(
    state: &ServiceState,
    headers: HeaderMap,
    body: Result<Json<EligibilityRequest>, JsonRejection>,
    view: View,
) -> Result<GroupMemberships, ApiError> {
    let mut stage = CheckStage::Authorization;
    let mut result = authorized_lookup(state, headers, body, view, &mut stage).await;
    let mut discovery = None;
    let mut joined_list = None;
    let outcome = match &mut result {
        Ok(Some(observed)) => {
            discovery = observed.discovery.take();
            joined_list = observed.joined_list;
            let reason = observed.rows.iter().find_map(|r| r.reason);
            reason.map_or(CheckOutcome::Complete, CheckOutcome::Unresolved)
        }
        Ok(None) => CheckOutcome::ConnectionRequired,
        Err(e) => match e.0 {
            ErrorCode::RateLimited => CheckOutcome::RateLimited,
            ErrorCode::Timeout => CheckOutcome::Timeout,
            ErrorCode::Unauthenticated | ErrorCode::Forbidden | ErrorCode::InvalidRequest => {
                CheckOutcome::Refused
            }
            _ => CheckOutcome::Unavailable,
        },
    };
    diagnostics::group_check(stage, outcome, discovery, joined_list);
    Ok(match result? {
        None => GroupMemberships {
            status: MembershipStatus::ConnectionRequired,
            complete: false,
            groups: Vec::new(),
        },
        Some(Observations { rows: groups, .. }) => GroupMemberships {
            status: MembershipStatus::Ok,
            complete: groups.iter().all(|row| row.reason.is_none()),
            groups,
        },
    })
}

async fn authorized_lookup(
    state: &ServiceState,
    headers: HeaderMap,
    body: Result<Json<EligibilityRequest>, JsonRejection>,
    view: View,
    stage: &mut CheckStage,
) -> Result<Option<Observations>, ApiError> {
    let direct = state.direct()?;
    let client = direct.authenticate(&headers)?;
    *stage = CheckStage::Request;
    let Json(request) = body.map_err(json_error)?;
    let view = match (view, request.joined_groups_consent.as_deref()) {
        (View::PerGroup, Some("v1")) => View::JoinedList,
        (original, None) => original,
        _ => return Err(invalid()),
    };
    let subject = &request.telegram_user_id;
    positive_channel_id(subject).ok_or_else(invalid)?;
    *stage = CheckStage::Policy;
    let hosted = state.hosted()?;
    let groups = candidates(hosted, direct, &client)?;
    if view == View::JoinedList && !groups.first().is_some_and(|group| group.list_allowed) {
        return Err(forbidden());
    }
    *stage = CheckStage::Request;
    if request
        .session_binding
        .as_deref()
        .is_some_and(|b| !transactions::opaque(b))
    {
        return Err(invalid());
    }
    *stage = CheckStage::Binding;
    let Some(binding) = request.session_binding.as_deref() else {
        return Ok(None);
    };
    let Some(generation) = tokens::bound_generation(hosted, &client, subject, binding).await?
    else {
        return Ok(None);
    };

    // No database or transition guard spans a Telegram call. Even a failed
    // lookup can race unlink, replacement or an invalidated login binding.
    let result = inspect(hosted, subject, &generation, &groups, view, stage).await;
    let lookup_stage = *stage;
    *stage = CheckStage::Revalidation;
    let _transition = hosted.transition.lock().await;
    if candidates(hosted, direct, &client)? != groups {
        return Err(forbidden());
    }
    if tokens::bound_generation(hosted, &client, subject, binding)
        .await?
        .as_ref()
        != Some(&generation)
    {
        return Ok(None);
    }
    *stage = lookup_stage;
    result
}

async fn inspect(
    hosted: &Hosted,
    subject: &str,
    generation: &AccountGeneration,
    groups: &[Target<'_>],
    view: View,
    stage: &mut CheckStage,
) -> Result<Option<Observations>, ApiError> {
    *stage = CheckStage::Account;
    let context = OperationContext::new(request_deadline(), hosted.cancellation.child_token());
    let lease = hosted
        .open_account(DIRECT_ISSUER, subject, generation, &context)
        .await?;
    tokio::select! {
        biased;
        _ = hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        _ = lease.cancellation().cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        _ = tokio::time::sleep_until(context.deadline()) => Err(ApiError::new(ErrorCode::Timeout)),
        result = probe(&lease, subject, groups,view,stage) => result,
    }
}

// Reserve the full cost up to the bucket capacity. Refill only between batches
// within the original deadline. ProbeTokens refunds the unattempted suffix.
struct Budget<'a> {
    limiter: &'a RateLimiter,
    batch: ProbeTokens<'a>,
    remaining: u32,
}

impl Budget<'_> {
    async fn admit(&mut self) -> Result<(), Error> {
        if self.batch.exhausted() {
            let count = self.remaining.min(self.limiter.capacity() as u32);
            self.batch =
                ProbeTokens::reserve(self.limiter, count, true, request_deadline()).await?;
        }
        self.batch.consume();
        self.remaining -= 1;
        Ok(())
    }
}

async fn probe(
    lease: &AccountLease<ActiveAccount>,
    subject: &str,
    groups: &[Target<'_>],
    view: View,
    stage: &mut CheckStage,
) -> Result<Option<Observations>, ApiError> {
    // The full list has no per-target probes. Reserve both identity checks
    // and admit pages individually under the same request deadline.
    let cost = if view == View::JoinedList {
        2
    } else {
        2 + groups.len() + groups.iter().filter(|g| g.username.is_some()).count()
    };
    let count = cost.min(lease.limiter().capacity() as usize) as u32;
    let batch = ProbeTokens::reserve(lease.limiter(), count, false, request_deadline())
        .await
        .map_err(from_telegram)?;
    let mut budget = Budget {
        limiter: lease.limiter(),
        batch,
        remaining: cost as u32,
    };
    *stage = CheckStage::Identity;
    budget.admit().await.map_err(from_telegram)?;
    if !owner::verify_admitted_owner(lease, subject).await? {
        return Ok(None);
    }
    let observed = if view == View::JoinedList {
        *stage = CheckStage::JoinedList;
        let ids: Vec<_> = groups.iter().map(|target| target.id).collect();
        let mut charged = cost;
        let result = lease
            .client()
            .client
            .joined_group_memberships_with_coverage(&ids, || {
                charged += 1;
                admit_discovery(lease.limiter(), charged)
            })
            .await;
        let (evidence, coverage) = match result {
            Ok((rows, coverage)) if rows.len() == groups.len() => (rows, coverage),
            Ok(_) => return Err(ApiError::new(ErrorCode::Unavailable)),
            Err(Error::Auth(_)) => return Ok(None),
            Err(error) => return Err(from_telegram(error)),
        };
        Observations {
            rows: groups
                .iter()
                .zip(evidence)
                .map(|(target, row)| row_from_evidence(target.name, row))
                .collect(),
            discovery: None,
            joined_list: Some(coverage),
        }
    } else {
        let Some(rows) = targeted(lease, groups, view, stage, &mut budget, cost).await? else {
            return Ok(None);
        };
        rows
    };
    let lookup_stage = *stage;
    *stage = CheckStage::Identity;
    budget.admit().await.map_err(from_telegram)?;
    if !owner::verify_admitted_owner(lease, subject).await? {
        return Ok(None);
    }
    *stage = lookup_stage;
    Ok(Some(observed))
}

async fn targeted(
    lease: &AccountLease<ActiveAccount>,
    groups: &[Target<'_>],
    view: View,
    stage: &mut CheckStage,
    budget: &mut Budget<'_>,
    cost: usize,
) -> Result<Option<Observations>, ApiError> {
    let mut results = Vec::with_capacity(groups.len());
    let mut stages = Vec::with_capacity(groups.len());
    let mut unresolved = Vec::new();
    let client = &lease.client().client;
    for target in groups {
        let evidence = if target.discover {
            *stage = CheckStage::Membership;
            budget.admit().await.map_err(from_telegram)?;
            match client.probe_unmapped_supergroup(target.id).await {
                Ok(None) => {
                    unresolved.push(results.len());
                    Ok(MembershipEvidence::UnresolvedPeer)
                }
                Ok(Some(row)) => Ok(row),
                Err(error) => Err(error),
            }
        } else if view == View::Aggregate && target.username.is_none() {
            // Preserve the v0.40 aggregate classifier and its error semantics.
            *stage = CheckStage::Membership;
            budget.admit().await.map_err(from_telegram)?;
            client
                .targeted_supergroup_membership(target.id)
                .await
                .map(|group| match group {
                    GroupMembership::Joined { .. } => MembershipEvidence::Member,
                    GroupMembership::NotJoined => MembershipEvidence::NotMember,
                    GroupMembership::Inconclusive => MembershipEvidence::Inconclusive,
                })
        } else {
            *stage = CheckStage::Membership;
            if target.username.is_some() {
                *stage = CheckStage::Resolution;
                budget.admit().await.map_err(from_telegram)?;
            }
            client
                .supergroup_membership_evidence(target.id, target.username, async || {
                    *stage = CheckStage::Membership;
                    budget.admit().await
                })
                .await
        };
        let Some(row) = probe_result(target.name, evidence, view)? else {
            return Ok(None);
        };
        stages.push(*stage);
        results.push(row);
    }
    let mut trace = None;
    if !unresolved.is_empty() {
        *stage = CheckStage::Resolution;
        let ids: Vec<_> = unresolved.iter().map(|&i| groups[i].id).collect();
        let retry_cost =
            cost + ids.len() + telegram_core::telegram::client::TelegramClient::MAX_DISCOVERY_PAGES;
        // Spend unused reservations from skipped alias rechecks first, leaving
        // one for the closing identity check. Admit later reads individually.
        let discovered = client
            .discover_group_memberships_traced(&ids, || {
                let prepaid = budget.remaining > 1 && !budget.batch.exhausted();
                if prepaid {
                    budget.batch.consume();
                    budget.remaining -= 1;
                }
                async move {
                    if !prepaid {
                        admit_discovery(lease.limiter(), retry_cost).await?;
                    }
                    Ok(())
                }
            })
            .await;
        budget.remaining = 1;
        let rows = match discovered {
            Ok((rows, details)) if rows.len() == ids.len() => {
                trace = Some(details);
                rows
            }
            Ok(_) => return Err(ApiError::new(ErrorCode::Unavailable)),
            Err(Error::Auth(_)) => return Ok(None),
            Err(error) => return Err(from_telegram(error)),
        };
        for (&index, evidence) in unresolved.iter().zip(rows) {
            stages[index] = CheckStage::Resolution;
            let Some(row) = probe_result(groups[index].name, evidence, view)? else {
                return Ok(None);
            };
            results[index] = row;
        }
    }
    *stage = results
        .iter()
        .zip(stages)
        .find_map(|(row, stage)| row.reason.map(|_| stage))
        .unwrap_or(CheckStage::Membership);
    let discovery = discovery_details(groups, &results, &unresolved, trace);
    Ok(Some(Observations {
        rows: results,
        discovery,
        joined_list: None,
    }))
}

fn discovery_details(
    groups: &[Target<'_>],
    results: &[MembershipRow],
    unresolved: &[usize],
    trace: Option<DiscoveryTrace>,
) -> Option<GroupDiscovery> {
    if !groups.first()?.diagnostics || groups.len() > 20 {
        return None;
    }
    let mut details = GroupDiscovery {
        main: FolderStop::NotStarted,
        archive: FolderStop::NotStarted,
        rows: groups
            .iter()
            .zip(results)
            .enumerate()
            .map(|(index, (target, result))| DiscoveryRow {
                ordinal: index + 1,
                stage: if target.username.is_some() {
                    DiscoveryPath::Alias
                } else {
                    DiscoveryPath::Direct
                },
                outcome: result
                    .reason
                    .map_or(CheckOutcome::Verified, CheckOutcome::Unresolved),
            })
            .collect(),
    };
    if let Some(trace) = trace {
        if trace.rows.len() != unresolved.len() {
            return None;
        }
        details.main = trace.main;
        details.archive = trace.archive;
        for (&index, stage) in unresolved.iter().zip(trace.rows) {
            details.rows.get_mut(index)?.stage = DiscoveryPath::Dialog(stage);
        }
    }
    Some(details)
}

async fn admit_discovery(limiter: &RateLimiter, retry_cost: usize) -> Result<(), Error> {
    match ProbeTokens::reserve(limiter, 1, true, request_deadline()).await {
        Ok(mut tokens) => tokens.consume(),
        // A client starts over at the first identity probe. Waiting for just
        // one token could starve the same late page on every new request.
        Err(Error::RateLimit {
            retry_after_seconds,
            detail,
        }) => {
            let missing = ((retry_cost as f64).min(limiter.capacity())
                - limiter.try_available_tokens()?)
            .max(0.0);
            let refill = (missing / limiter.refill_rate()).ceil() as u64;
            return Err(Error::RateLimit {
                retry_after_seconds: retry_after_seconds.max(refill),
                detail,
            });
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn probe_result(
    name: &str,
    evidence: Result<MembershipEvidence, Error>,
    view: View,
) -> Result<Option<MembershipRow>, ApiError> {
    Ok(Some(match evidence {
        Ok(evidence) => row_from_evidence(name, evidence),
        Err(Error::Auth(_)) => return Ok(None),
        Err(Error::Timeout { .. }) if view == View::PerGroup => {
            unavailable(name, MembershipReason::Timeout)
        }
        Err(Error::TelegramApi(_)) if view == View::PerGroup => {
            unavailable(name, MembershipReason::UpstreamUnavailable)
        }
        Err(error) => return Err(from_telegram(error)),
    }))
}

fn row_from_evidence(name: &str, evidence: MembershipEvidence) -> MembershipRow {
    use MembershipEvidence as Evidence;
    let (membership, join_action) = match evidence {
        Evidence::Member => (Membership::Member, JoinAction::None),
        Evidence::NotMember => (Membership::NotMember, JoinAction::Manual),
        Evidence::AccessDenied => return unavailable(name, MembershipReason::AccessDenied),
        Evidence::Inconclusive => return unavailable(name, MembershipReason::Inconclusive),
        Evidence::UnresolvedPeer => return unavailable(name, MembershipReason::UnresolvedPeer),
        Evidence::TargetMismatch => return unavailable(name, MembershipReason::TargetMismatch),
    };
    MembershipRow {
        group_ref: name.to_owned(),
        membership,
        join_action,
        reason: None,
    }
}

fn unavailable(name: &str, reason: MembershipReason) -> MembershipRow {
    let join_action = match reason {
        MembershipReason::UpstreamUnavailable | MembershipReason::Timeout => JoinAction::None,
        _ => JoinAction::Manual,
    };
    MembershipRow {
        group_ref: name.to_owned(),
        membership: Membership::Unavailable,
        reason: Some(reason),
        join_action,
    }
}
