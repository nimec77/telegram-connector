//! Ephemeral thumbnail handles. Every hit still requires current Telegram authorization.

use super::{Binding, Source, Ticket, missing};
use crate::contracts::ErrorCode;
use crate::identity::unix_now;
use crate::service::authorization::ReadAccess;
use crate::service::{AccountGeneration, ApiError};
use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

const CAPACITY: usize = 256;
const TTL: Duration = Duration::from_secs(300);
const MISS_TTL: Duration = Duration::from_secs(10);

pub(in crate::service) struct AvatarStore {
    entries: Mutex<VecDeque<Entry>>,
    pub(super) work: Semaphore,
}

impl Default for AvatarStore {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            work: Semaphore::new(4),
        }
    }
}

struct Entry {
    owner: Binding,
    source: Source,
    until: Instant,
    image: Option<(Ticket, Bytes)>,
}

impl Entry {
    fn matches(&self, owner: &Binding, source: &Source) -> bool {
        &self.owner == owner
            && self.source.user == source.user
            && self.source.kind == source.kind
            && Arc::ptr_eq(&self.source.photo, &source.photo)
    }
}

fn unavailable() -> ApiError {
    ApiError::new(ErrorCode::Unavailable)
}

impl AvatarStore {
    fn live(&self) -> Result<MutexGuard<'_, VecDeque<Entry>>, ApiError> {
        let mut entries = self.entries.lock().map_err(|_| unavailable())?;
        let now = Instant::now();
        let unix = unix_now()?;
        entries.retain(|e| {
            e.until > now
                && e.image
                    .as_ref()
                    .is_none_or(|(t, _)| t.expires_at_unix > unix)
        });
        Ok(entries)
    }

    pub(in crate::service) fn purge_expired(&self) {
        drop(self.live());
    }

    pub(in crate::service) fn invalidate(
        &self,
        generation: &AccountGeneration,
        client: Option<&str>,
    ) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|entry| {
                &entry.owner.generation != generation
                    || client.is_some_and(|id| entry.owner.client != id)
            });
        }
    }

    pub(super) fn lookup(
        &self,
        owner: &Binding,
        handle: &str,
    ) -> Result<(Source, Bytes), ApiError> {
        self.live()?
            .iter()
            .find_map(|entry| {
                let (ticket, jpeg) = entry.image.as_ref()?;
                (&entry.owner == owner && ticket.handle == handle)
                    .then(|| (entry.source.clone(), jpeg.clone()))
            })
            .ok_or_else(missing)
    }

    // Outer None is a cold lookup. An entry without an image is a short negative cache hit.
    pub(super) fn cached(
        &self,
        owner: &Binding,
        source: &Source,
    ) -> Result<Option<Option<Bytes>>, ApiError> {
        Ok(self
            .live()?
            .iter()
            .rev()
            .find(|e| e.matches(owner, source))
            .map(|e| e.image.as_ref().map(|(_, bytes)| bytes.clone())))
    }

    pub(super) fn removed(&self, owner: &Binding, source: Source) -> Result<(), ApiError> {
        // All clients of this generation rely on the same observed Telegram profile.
        self.live()?
            .retain(|entry| !Arc::ptr_eq(&entry.source.photo, &source.photo));
        self.miss(owner, source)
    }

    pub(super) fn miss(&self, owner: &Binding, source: Source) -> Result<(), ApiError> {
        let mut entries = self.live()?;
        entries.retain(|e| e.image.is_some() || !e.matches(owner, &source));
        Self::insert(
            &mut entries,
            Entry {
                owner: owner.clone(),
                source,
                until: Instant::now() + MISS_TTL,
                image: None,
            },
        );
        Ok(())
    }

    pub(super) fn issue(
        &self,
        access: &ReadAccess,
        owner: &Binding,
        source: Source,
        jpeg: Bytes,
    ) -> Result<Ticket, ApiError> {
        let mut random = [0_u8; 24];
        getrandom::fill(&mut random).map_err(|_| unavailable())?;
        let mut version = Sha256::new();
        version.update(owner.generation.id());
        version.update(source.photo.to_be_bytes());
        version.update(&jpeg);
        let ticket = Ticket {
            author_id: source.user.to_string(),
            handle: URL_SAFE_NO_PAD.encode(random),
            version: URL_SAFE_NO_PAD.encode(version.finalize()),
            expires_at_unix: (unix_now()? + TTL.as_secs()).min(access.identity.expires_at()),
        };
        let until = (Instant::now() + TTL).min(access.credential_deadline());
        let mut entries = self.live()?;
        if entries.iter().any(|e| {
            e.image
                .as_ref()
                .is_some_and(|(t, _)| t.handle == ticket.handle)
        }) {
            return Err(unavailable());
        }
        Self::insert(
            &mut entries,
            Entry {
                owner: owner.clone(),
                source,
                until,
                image: Some((ticket.clone(), jpeg)),
            },
        );
        Ok(ticket)
    }

    fn insert(entries: &mut VecDeque<Entry>, entry: Entry) {
        if entries.len() == CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}
