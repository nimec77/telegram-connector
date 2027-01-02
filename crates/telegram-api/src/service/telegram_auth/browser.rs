//! In-memory browser bindings. Unfinished attempts and one-time proofs never survive a restart.

use super::login::Challenge;
use super::transactions::{Code, Handoff};
use super::{ApiError, Direct, forbidden, limited, unauthenticated};
use crate::contracts::ErrorCode;
use crate::identity::{VerifiedIdentity, unix_now};
use crate::service::browser_auth::{cookie, random_value, same_token, set_cookie};
use crate::service::linking::LoginReservation;
use crate::service::{AccountGeneration, ServiceState, single_header};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, MutexGuard};
use std::time::Duration;
use telegram_core::operations::CancellationToken;
use tokio::sync::Mutex;
use tokio::time::Instant;

const ATTEMPT: &str = "__Host-direct_attempt";
const OWNER: &str = "__Host-direct_owner";
const DEVICE: &str = "__Host-direct_device";
pub(super) const WINDOW: Duration = Duration::from_secs(300);
const SESSION: Duration = Duration::from_secs(900);

#[derive(Default)]
pub(super) struct Memory {
    #[cfg(test)]
    pub stop_join_after_mark: bool,
    pub joins: HashMap<[u8; 32], super::joins::Ticket>,
    pub requests: HashMap<String, Handoff>,
    pub codes: HashMap<[u8; 32], Code>,
    pub states: HashMap<[u8; 32], Instant>,
    attempts: HashMap<String, Arc<Slot>>,
    owners: HashMap<String, Arc<Slot>>,
    starts: HashMap<String, VecDeque<Instant>>,
    waits: HashMap<IpAddr, Instant>,
    // A still-anonymous sign-in may identify itself as a just-unlinked owner.
    unlinked: HashMap<String, Instant>,
}

pub(super) struct Slot {
    pub csrf: String,
    pub expires: Instant,
    pub cancel: CancellationToken,
    pub identity: Option<VerifiedIdentity>,
    expected: Option<i64>,
    pub flow: Mutex<Flow>,
}

#[derive(Default)]
pub(super) struct Flow {
    pub handoff: Option<Handoff>,
    pub challenge: Option<Challenge>,
    pub proof: Option<Proof>,
}

pub(super) struct Proof {
    pub generation: AccountGeneration,
    pub reservation: Option<(LoginReservation, tokio::sync::OwnedSemaphorePermit)>,
    pub replace: Option<AccountGeneration>,
    pub expires: Instant,
}

impl Flow {
    pub fn retained(&self) -> Result<&AccountGeneration, ApiError> {
        self.proof
            .as_ref()
            .filter(|p| p.reservation.is_none())
            .map(|p| &p.generation)
            .ok_or_else(forbidden)
    }
}

impl Slot {
    pub fn identity(&self) -> Result<&VerifiedIdentity, ApiError> {
        self.identity.as_ref().ok_or_else(unauthenticated)
    }

    pub fn check(&self) -> Result<(), ApiError> {
        if self.cancel.is_cancelled() || self.expires <= Instant::now() {
            return Err(unauthenticated());
        }
        Ok(())
    }
}

fn source(headers: &HeaderMap) -> IpAddr {
    single_header(headers, HeaderName::from_static("x-real-ip"))
        .and_then(|v| v.parse::<IpAddr>().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

impl Memory {
    pub fn flood(&mut self, headers: &HeaderMap, wait: u64) {
        let ip = source(headers);
        if self.waits.len() < 4096 || self.waits.contains_key(&ip) {
            let until = Instant::now() + Duration::from_secs(wait.min(u64::from(u32::MAX)));
            self.waits
                .entry(ip)
                .and_modify(|old| *old = (*old).max(until))
                .or_insert(until);
        }
    }

    fn purge(&mut self) {
        let now = Instant::now();
        self.joins.retain(|_, ticket| ticket.expires() > now);
        self.unlinked.retain(|_, until| *until > now);
        self.waits.retain(|_, until| *until > now);
        self.requests.retain(|_, r| r.expires > now);
        self.codes.retain(|_, c| c.expires > now);
        self.states.retain(|_, deadline| *deadline > now);
        for map in [&mut self.attempts, &mut self.owners] {
            map.retain(|_, slot| {
                if slot.check().is_err() {
                    slot.cancel.cancel();
                    return false;
                }
                if let Ok(mut flow) = slot.flow.try_lock() {
                    if flow.proof.as_ref().is_some_and(|p| p.reservation.is_some())
                        && flow.proof.as_ref().is_some_and(|p| p.expires <= now)
                    {
                        slot.cancel.cancel();
                        return false;
                    }
                    if flow.handoff.as_ref().is_some_and(|r| r.expires <= now) {
                        flow.handoff = None;
                    }
                }
                true
            });
        }
        self.starts.retain(|_, times| {
            times.retain(|t| *t + WINDOW > now);
            !times.is_empty()
        });
    }

    pub fn charge(&mut self, key: String, max: usize) -> Result<(), ApiError> {
        if self.starts.len() >= 4096 && !self.starts.contains_key(&key) {
            return Err(limited());
        }
        let history = self.starts.entry(key).or_default();
        if history.len() >= max {
            return Err(ApiError::rate_limited(
                (history[0] + WINDOW)
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    + 1,
            ));
        }
        history.push_back(Instant::now());
        Ok(())
    }

    pub fn start(&mut self, headers: &HeaderMap, flow: &Flow) -> Result<(), ApiError> {
        let source = source(headers);
        if let Some(until) = self.waits.get(&source) {
            return Err(ApiError::rate_limited(
                until.saturating_duration_since(Instant::now()).as_secs() + 1,
            ));
        }
        let device = cookie(headers, DEVICE)?;
        self.charge(format!("ip:{source}"), 12)?;
        self.charge(format!("browser:{device}"), 4)?;
        if let Some(request) = &flow.handoff {
            self.charge(format!("app:{}", request.client), 128)?;
        }
        Ok(())
    }

    fn clear(&mut self, headers: &HeaderMap, owner: bool) {
        let (name, map) = if owner {
            (OWNER, &mut self.owners)
        } else {
            (ATTEMPT, &mut self.attempts)
        };
        if let Ok(key) = cookie(headers, name)
            && let Some(old) = map.remove(&key)
        {
            old.cancel.cancel();
        }
    }

    pub fn invalidate(&mut self, subject: &str, except: Option<&Arc<Slot>>) {
        self.joins.retain(|_, ticket| ticket.subject() != subject);
        self.unlinked
            .insert(subject.to_owned(), Instant::now() + WINDOW);
        let expected = subject.parse::<i64>().ok();
        self.requests
            .retain(|_, request| request.expected != expected);
        self.attempts.retain(|_, slot| {
            if slot.expected == expected {
                slot.cancel.cancel();
                return false;
            }
            true
        });
        self.owners.retain(|_, slot| {
            if slot
                .identity
                .as_ref()
                .is_some_and(|id| id.principal().subject() == subject)
                && !except.is_some_and(|keep| Arc::ptr_eq(keep, slot))
            {
                slot.cancel.cancel();
                false
            } else {
                true
            }
        });
        self.codes.retain(|_, c| c.subject != subject);
    }

    pub fn bind(
        &mut self,
        headers: &HeaderMap,
        handoff: Option<Handoff>,
        response: &mut Response,
    ) -> Result<(), ApiError> {
        self.clear(headers, false);
        // Idle page loads have a separate bound. The pending semaphore covers every
        // live Telegram challenge, including those in flight or awaiting retention.
        if self.attempts.len() >= 512 {
            return Err(limited());
        }
        let id = random_value()?;
        let expires = handoff
            .as_ref()
            .map_or_else(|| Instant::now() + WINDOW, |r| r.expires);
        let slot = Slot {
            csrf: random_value()?,
            expires,
            cancel: CancellationToken::new(),
            identity: None,
            expected: handoff.as_ref().and_then(|request| request.expected),
            flow: Mutex::new(Flow {
                handoff,
                ..Flow::default()
            }),
        };
        response.headers_mut().append(
            header::SET_COOKIE,
            set_cookie(ATTEMPT, &id, WINDOW.as_secs())?,
        );
        let device = match cookie(headers, DEVICE) {
            Ok(device) => device,
            Err(_) => random_value()?,
        };
        response.headers_mut().append(
            header::SET_COOKIE,
            set_cookie(DEVICE, &device, SESSION.as_secs())?,
        );
        self.attempts.insert(id, Arc::new(slot));
        Ok(())
    }

    pub fn verify(
        &mut self,
        headers: &HeaderMap,
        slot: &Slot,
        flow: &mut Flow,
        id: i64,
        proof: Proof,
    ) -> Result<(Arc<Slot>, HeaderMap), ApiError> {
        slot.check()?;
        if self
            .unlinked
            .get(&id.to_string())
            .is_some_and(|until| slot.expires <= *until)
        {
            slot.cancel.cancel();
            return Err(unauthenticated());
        }
        self.charge(format!("owner:{id}"), 4)?;
        if self.owners.len() >= 512 {
            return Err(limited());
        }
        let session = random_value()?;
        let now = unix_now()?;
        let owner = Arc::new(Slot {
            csrf: random_value()?,
            expires: Instant::now() + SESSION,
            expected: None,
            identity: Some(VerifiedIdentity::native(
                &id.to_string(),
                super::OWNER,
                crate::contracts::Scope::Link,
                now + SESSION.as_secs(),
            )),
            cancel: CancellationToken::new(),
            flow: Mutex::new(Flow {
                handoff: flow.handoff.take(),
                proof: Some(proof),
                challenge: None,
            }),
        });
        let mut cookies = HeaderMap::new();
        cookies.append(header::SET_COOKIE, set_cookie(ATTEMPT, "", 0)?);
        cookies.append(
            header::SET_COOKIE,
            set_cookie(OWNER, &session, SESSION.as_secs())?,
        );
        self.clear(headers, false);
        self.clear(headers, true);
        self.owners.insert(session, Arc::clone(&owner));
        Ok((owner, cookies))
    }
}

impl Direct {
    pub(super) fn memory(&self) -> Result<MutexGuard<'_, Memory>, ApiError> {
        let mut memory = self
            .memory
            .lock()
            .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
        memory.purge();
        Ok(memory)
    }

    // A second tab can rotate the owner cookie between the grant and group
    // reads. Bind the bundled picker to its original tab while supporting
    // existing same-origin readers that omit the optional CSRF header.
    pub(super) fn picker_slot(&self, headers: &HeaderMap) -> Result<Arc<Slot>, ApiError> {
        let slot = self.slot(headers, false)?;
        if headers.contains_key("x-csrf-token")
            && !single_header(headers, HeaderName::from_static("x-csrf-token"))
                .is_some_and(|value| same_token(&slot.csrf, value))
        {
            return Err(forbidden());
        }
        Ok(slot)
    }

    pub(super) fn slot(&self, h: &HeaderMap, mutation: bool) -> Result<Arc<Slot>, ApiError> {
        if h.contains_key(header::AUTHORIZATION) {
            return Err(forbidden());
        }
        let memory = self.memory()?;
        let slot = cookie(h, ATTEMPT)
            .ok()
            .and_then(|id| memory.attempts.get(&id))
            .or_else(|| cookie(h, OWNER).ok().and_then(|id| memory.owners.get(&id)))
            .cloned()
            .ok_or_else(unauthenticated)?;
        let origin = single_header(h, header::ORIGIN);
        if mutation {
            if origin != Some(self.origin.as_str())
                || !single_header(h, HeaderName::from_static("x-csrf-token"))
                    .is_some_and(|value| same_token(&slot.csrf, value))
            {
                return Err(forbidden());
            }
        } else if origin != Some(self.origin.as_str())
            && (h.contains_key(header::ORIGIN)
                || single_header(h, HeaderName::from_static("sec-fetch-site"))
                    != Some("same-origin"))
        {
            return Err(forbidden());
        }
        Ok(slot)
    }
}

pub(super) async fn page(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let mut response = Html(include_str!("account.html")).into_response();
    let mut memory = state.direct()?.memory()?;
    if !cookie(&headers, ATTEMPT).is_ok_and(|id| memory.attempts.contains_key(&id))
        && !cookie(&headers, OWNER).is_ok_and(|id| memory.owners.contains_key(&id))
    {
        memory.charge(format!("page:{}", source(&headers)), 12)?;
        memory.bind(&headers, None, &mut response)?;
    }
    Ok(response)
}

pub(super) async fn cancel(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    end_session(&state, &headers, true).await
}

async fn end_session(
    state: &ServiceState,
    headers: &HeaderMap,
    change: bool,
) -> Result<Response, ApiError> {
    let direct = state.direct()?;
    let slot = direct.slot(headers, true)?;
    let _guard = state.hosted()?.transition.lock().await;
    slot.check()?;
    let mut memory = direct.memory()?;
    let owner = slot.identity.is_some();
    let mut response = StatusCode::NO_CONTENT.into_response();
    if owner && change {
        let mut flow = slot.flow.try_lock().map_err(|_| super::conflict())?;
        if let Some(request) = flow
            .handoff
            .as_ref()
            .filter(|request| request.expires > Instant::now())
        {
            memory.bind(headers, Some(request.clone()), &mut response)?;
            flow.handoff = None;
        }
    }
    memory.clear(headers, owner);
    response.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(if owner { OWNER } else { ATTEMPT }, "", 0)?,
    );
    Ok(response)
}

pub(super) async fn logout(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.direct()?.slot(&headers, true)?.identity()?;
    end_session(&state, &headers, false).await
}

pub(super) fn watch(state: &Arc<ServiceState>) {
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(state) = weak.upgrade() else { break };
            if let Ok(direct) = state.direct()
                && let Ok(memory) = direct.memory()
                && state
                    .hosted
                    .as_ref()
                    .is_none_or(|hosted| hosted.cancellation.is_cancelled())
            {
                for slot in memory.attempts.values().chain(memory.owners.values()) {
                    slot.cancel.cancel();
                }
                break;
            }
        }
    });
}
