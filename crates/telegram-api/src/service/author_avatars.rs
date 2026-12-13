//! Direct client reads for authors observed in the current recording period.

mod store;
use super::accounts::ActiveAccount;
use super::authorization::ReadAccess;
use super::group_capture::Capture;
use super::registry::AccountLease;
use super::{AccountGeneration, ApiError, ServiceState, group_changes, json_error};
use crate::contracts::ErrorCode;
use crate::contracts::groups::{AuthorKind, GroupRef};
use crate::identity::Principal;
use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use futures::StreamExt as _;
use grammers_client::session::types::PeerId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
pub(super) use store::AvatarStore;
use telegram_core::error::Error;
use telegram_core::telegram::client::AuthorPhoto;
use tokio::time::{Instant, sleep_until, timeout_at};

#[derive(Deserialize)]
pub(super) struct Request {
    message_ids: Vec<String>,
    // Force object decoding. Derived named structs otherwise also accept positional arrays.
    #[serde(flatten)]
    extra: HashMap<String, serde::de::IgnoredAny>,
}

impl Request {
    fn validate(self) -> Result<Vec<i32>, ApiError> {
        if !self.extra.is_empty() || !(1..=20).contains(&self.message_ids.len()) {
            return Err(invalid());
        }
        let mut ids = Vec::with_capacity(self.message_ids.len());
        for raw in self.message_ids {
            let id: i32 = raw.parse().map_err(|_| invalid())?;
            if id <= 0 || id.to_string() != raw || ids.contains(&id) {
                return Err(invalid());
            }
            ids.push(id);
        }
        Ok(ids)
    }
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn missing() -> ApiError {
    ApiError::new(ErrorCode::UnavailableResource)
}

async fn authorize(state: &Arc<ServiceState>, headers: &HeaderMap) -> Result<ReadAccess, ApiError> {
    let access = ReadAccess::direct_read(state, headers).await?;
    if !access
        .hosted
        .config
        .author_avatar_clients
        .contains(access.identity.client_id())
    {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    Ok(access)
}

pub(super) async fn lookup(
    State(state): State<Arc<ServiceState>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<Request>, JsonRejection>,
) -> Result<Response, ApiError> {
    let access = authorize(&state, &headers).await?;
    let Path(name) = path.map_err(|_| invalid())?;
    let Json(body) = body.map_err(json_error)?;
    serve(&access, &name, Action::Batch(body.validate()?)).await
}

pub(super) async fn download(
    State(state): State<Arc<ServiceState>>,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let access = authorize(&state, &headers).await?;
    let Path((name, handle)) = path.map_err(|_| missing())?;
    if handle.len() != 32
        || !handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(missing());
    }
    serve(&access, &name, Action::Image(handle)).await
}

enum Action {
    Batch(Vec<i32>),
    Image(String),
}

#[derive(Clone, Eq, PartialEq)]
struct Binding {
    principal: Principal,
    client: String,
    generation: AccountGeneration,
    revision: u64,
    group: GroupRef,
    epoch: u64,
}

#[derive(Clone)]
struct Source {
    message: i32,
    user: i64,
    kind: AuthorKind,
    photo: Arc<i64>,
}

#[derive(Clone, Serialize)]
struct Ticket {
    author_id: String,
    version: String,
    handle: String,
    expires_at_unix: u64,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Item {
    Available {
        message_id: String,
        #[serde(flatten)]
        ticket: Ticket,
    },
    Unavailable {
        message_id: String,
    },
}

#[derive(Serialize)]
struct Batch {
    results: Vec<Item>,
}

struct Operation<'a> {
    access: &'a ReadAccess,
    binding: Binding,
    lease: &'a AccountLease<ActiveAccount>,
    capture: &'a Capture,
    name: &'a str,
    peer: PeerId,
}

async fn serve(access: &ReadAccess, name: &str, action: Action) -> Result<Response, ApiError> {
    let group = name.parse().map_err(|_| invalid())?;
    group_changes::require_group(access, group, name)?;
    let peer = match group {
        GroupRef::Chat(id) => PeerId::chat(id),
        GroupRef::Supergroup(id) => PeerId::channel(id),
    }
    .ok_or_else(invalid)?;
    let work = async {
        let mut grants = access.hosted.grant_changes.subscribe();
        let mut selections = access.hosted.groups.consent_changes.subscribe();
        let consent = group_changes::recording(access, name).await?;
        let binding = Binding {
            principal: access.identity.principal().clone(),
            client: access.identity.client_id().to_owned(),
            generation: access.generation.clone(),
            revision: access.grant.revision,
            group,
            epoch: consent.epoch,
        };
        // Only a resident recording can hold observed photo metadata.
        let lease = access.hosted.recording_lease(&access.generation)?;
        access.revalidate().await?;
        let capture = lease.client().capture.as_deref().ok_or_else(missing)?;
        let op = Operation {
            access,
            binding,
            lease: &lease,
            capture,
            name,
            peer,
        };
        let revoked = async {
            loop {
                tokio::select! {
                    _ = grants.recv() => access.revalidate().await?,
                    result = selections.changed() => {
                        result.map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
                        if group_changes::recording(access, name).await? != consent {
                            return Err(missing());
                        }
                    }
                }
            }
        };
        tokio::select! {
            biased;
            _ = op.lease.cancellation().cancelled() => Err(missing()),
            result = revoked => result,
            result = op.run(action) => result,
        }
    };
    let mut response = tokio::select! {
        biased;
        _ = sleep_until(access.credential_deadline()) => Err(ApiError::new(ErrorCode::Unauthenticated)),
        _ = sleep_until(access.opening_context().deadline()) => Err(ApiError::new(ErrorCode::Timeout)),
        _ = access.hosted.cancellation.cancelled() => Err(ApiError::new(ErrorCode::Unavailable)),
        result = work => result,
    }?;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

impl Operation<'_> {
    async fn run(&self, action: Action) -> Result<Response, ApiError> {
        let losses = self.capture.membership_losses().await;
        let membership = group_changes::require_membership_preserving(
            self.lease,
            self.binding.group,
            self.capture.membership_reserve().await,
        );
        match action {
            Action::Batch(ids) => {
                membership.await?;
                self.batch(losses, ids).await
            }
            Action::Image(handle) => {
                let (source, _) = self.access.hosted.avatars.lookup(&self.binding, &handle)?;
                membership.await?;
                self.image(losses, &handle, source).await
            }
        }
    }

    async fn current(&self, losses: u64) -> Result<tokio::sync::MutexGuard<'_, ()>, ApiError> {
        let guard = self.access.current().await?;
        if group_changes::recording(self.access, self.name)
            .await?
            .epoch
            != self.binding.epoch
            || self.capture.membership_losses().await != losses
        {
            return Err(missing());
        }
        Ok(guard)
    }

    async fn authors(&self, ids: &[i32]) -> Result<HashMap<i32, (i64, AuthorKind)>, ApiError> {
        Ok(self
            .access
            .hosted
            .groups
            .journal()?
            .avatar_authors(
                self.binding.generation.id(),
                self.name,
                self.binding.epoch,
                ids,
            )
            .await?)
    }

    async fn charge(&self, tokens: u32) -> Result<(), Error> {
        // The owner may have selected another recording during the previous RPC.
        let reserve = self.capture.membership_reserve().await;
        let retry = self
            .capture
            .avatar_retry_at
            .lock()
            .map_err(|_| Error::Internal("Avatar admission unavailable"))?;
        if let Some(remaining) = retry.and_then(|at| at.checked_duration_since(Instant::now())) {
            return Err(Error::RateLimit {
                retry_after_seconds: remaining.as_secs().saturating_add(1),
                detail: String::new(),
            });
        }
        self.lease.limiter().acquire_preserving(tokens, reserve)
    }

    fn observe_wait(&self, error: &Error) {
        if let Error::RateLimit {
            retry_after_seconds,
            ..
        } = error
            && let Ok(mut retry) = self.capture.avatar_retry_at.lock()
        {
            // Telegram wait values are unsigned 32-bit seconds.
            let until = Instant::now()
                + Duration::from_secs((*retry_after_seconds).clamp(1, u32::MAX.into()));
            *retry = Some(retry.map_or(until, |old| old.max(until)));
        }
    }

    async fn probe(&self, source: &Source) -> Result<Option<AuthorPhoto>, Error> {
        self.charge(1).await?;
        let photo = self
            .lease
            .client()
            .client
            .author_photo(self.peer, source.message, source.user)
            .await
            .inspect_err(|error| self.observe_wait(error))?;
        Ok(photo.filter(|p| {
            p.photo_id() == *source.photo && p.bot() == (source.kind == AuthorKind::Bot)
        }))
    }

    async fn image(&self, losses: u64, handle: &str, source: Source) -> Result<Response, ApiError> {
        let store = &self.access.hosted.avatars;
        if !self.retained(&source).await? {
            return Err(missing());
        }
        {
            let _permit = store
                .work
                .try_acquire()
                .map_err(|_| ApiError::new(ErrorCode::RateLimited))?;
            if self
                .probe(&source)
                .await
                .map_err(super::http_error::from_telegram)?
                .is_none()
            {
                store.removed(&self.binding, source)?;
                return Err(missing());
            }
        }
        let _transition = self.current(losses).await?;
        if !self.retained(&source).await? {
            return Err(missing());
        }
        let (_, bytes) = store.lookup(&self.binding, handle)?;
        Ok((
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response())
    }

    async fn retained(&self, source: &Source) -> Result<bool, ApiError> {
        Ok(self.authors(&[source.message]).await?.get(&source.message)
            == Some(&(source.user, source.kind))
            && source.observed(self.capture).await)
    }

    async fn batch(&self, losses: u64, ids: Vec<i32>) -> Result<Response, ApiError> {
        let authors = self.authors(&ids).await?;
        let mut sources = Vec::new();
        for &message in &ids {
            if let Some(&(user, kind)) = authors.get(&message)
                && !sources.iter().any(|s: &Source| s.user == user)
                && let Some(photo) = self.capture.avatar(user, kind).await
            {
                sources.push(Source {
                    message,
                    user,
                    kind,
                    photo,
                });
            }
        }
        // Keep time for local publication even when one or more downloads stall.
        let now = Instant::now();
        let remaining = self
            .access
            .opening_context()
            .deadline()
            .saturating_duration_since(now);
        let budget = Duration::from_secs(self.access.hosted.config.telegram.timeouts.download_secs)
            .min(Duration::from_secs(6))
            .min(remaining * 3 / 4);
        let deadline = now + budget;
        let jobs = futures::stream::iter(sources)
            .map(|source| async move {
                let result = self.fetch(&source, deadline).await;
                (source, result)
            })
            .buffer_unordered(4);
        tokio::pin!(jobs);
        let mut downloaded = Vec::new();
        while let Some((source, result)) = jobs.next().await {
            if let Some(jpeg) = result? {
                downloaded.push((source, jpeg));
            }
        }
        let _transition = self.current(losses).await?;
        let mut tickets = HashMap::new();
        let retained = if downloaded.is_empty() {
            HashMap::new()
        } else {
            self.authors(&ids).await?
        };
        for (source, jpeg) in downloaded {
            if retained.get(&source.message) == Some(&(source.user, source.kind))
                && source.observed(self.capture).await
            {
                let key = (source.user, source.kind);
                let ticket =
                    self.access
                        .hosted
                        .avatars
                        .issue(self.access, &self.binding, source, jpeg)?;
                tickets.insert(key, ticket);
            }
        }
        let results = ids
            .into_iter()
            .map(|id| {
                let message_id = id.to_string();
                let ticket = authors
                    .get(&id)
                    .filter(|&a| retained.get(&id) == Some(a))
                    .and_then(|author| tickets.get(author));
                match ticket {
                    Some(ticket) => Item::Available {
                        message_id,
                        ticket: ticket.clone(),
                    },
                    None => Item::Unavailable { message_id },
                }
            })
            .collect();
        Ok(Json(Batch { results }).into_response())
    }

    async fn fetch(&self, source: &Source, deadline: Instant) -> Result<Option<Bytes>, ApiError> {
        let store = &self.access.hosted.avatars;
        let cached = store.cached(&self.binding, source)?;
        if matches!(cached, Some(None)) || Instant::now() >= deadline {
            return Ok(None);
        }
        let fetch = async {
            let _permit = store.work.acquire().await.map_err(|_| Error::Cancelled)?;
            let Some(photo) = self.probe(source).await? else {
                return Ok(None);
            };
            if let Some(bytes) = cached.flatten() {
                return Ok(Some(bytes));
            }
            let cost = self
                .access
                .hosted
                .config
                .rate_limiting
                .media_download_cost
                .max(1);
            self.charge(cost).await?;
            self.lease
                .client()
                .client
                .download_author_avatar(&photo)
                .await
                .inspect_err(|error| self.observe_wait(error))
                .map(|bytes| Some(Bytes::from(bytes)))
        };
        let until = deadline.min(Instant::now() + Duration::from_secs(2));
        match timeout_at(until, fetch).await {
            Ok(Ok(Some(bytes))) => Ok(Some(bytes)),
            Ok(Err(Error::RateLimit { .. })) => Ok(None),
            Ok(Ok(None)) => {
                store.removed(&self.binding, source.clone())?;
                Ok(None)
            }
            // Transport and decoding failures degrade this author only.
            Ok(Err(_)) | Err(_) => {
                store.miss(&self.binding, source.clone())?;
                Ok(None)
            }
        }
    }
}

impl Source {
    async fn observed(&self, capture: &Capture) -> bool {
        capture
            .avatar(self.user, self.kind)
            .await
            .is_some_and(|id| Arc::ptr_eq(&id, &self.photo))
    }
}
