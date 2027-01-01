//! Separate credentials for session checks and personal sending. No bearer
//! material leaves the exchange response or enters the delivery ledger.

use crate::contracts::{ErrorCode, GroupSendGrant, Scope};
use crate::identity::{DIRECT_ISSUER, VerifiedIdentity, unix_now};
use crate::service::accounts::Hosted;
use crate::service::browser_auth::{random_value, same_token};
use crate::service::storage::{db_failure, integer};
use crate::service::{AccountGeneration, ApiError, single_header};
use axum::http::{HeaderMap, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use libsql::params;
use serde::Serialize;
use sha2::{Digest as _, Sha256};

const ACCESS_SECONDS: u64 = 300;
const FAMILY_SECONDS: u64 = 30 * 86_400;

// At normal five-minute renewal a 30-day connection uses 8,640 rows.
// Cap early refreshes as well, so replay detection cannot grow unbounded.
const ROTATION_LIMIT: i64 = 20_000;

// A writer has at most one family per (generation, client). Revocation,
// consent replacement and unlink also remove all its replay evidence.
// Capture spent digests in the same SQLite statement as the rotation.
pub(in crate::service) const SCHEMA: &str = "
CREATE TABLE native_writers (
    generation TEXT NOT NULL,
    client TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > issued_at),
    rotations INTEGER NOT NULL DEFAULT 0,
    access_digest BLOB NOT NULL UNIQUE CHECK (length(access_digest) = 32),
    refresh_digest BLOB NOT NULL UNIQUE CHECK (length(refresh_digest) = 32),
    PRIMARY KEY (generation,client),
    FOREIGN KEY (generation,client) REFERENCES group_send_grants(generation,client) ON DELETE CASCADE
) STRICT;
CREATE TABLE native_spent (
    refresh_digest BLOB PRIMARY KEY,
    access_digest BLOB NOT NULL UNIQUE,
    generation TEXT NOT NULL,
    client TEXT NOT NULL,
    FOREIGN KEY (generation,client) REFERENCES native_writers(generation,client) ON DELETE CASCADE
) STRICT;
CREATE INDEX native_spent_owner ON native_spent(generation,client);
CREATE TRIGGER native_rotation BEFORE UPDATE OF refresh_digest ON native_writers BEGIN
    INSERT INTO native_spent(refresh_digest,access_digest,generation,client)
    VALUES(OLD.refresh_digest,OLD.access_digest,OLD.generation,OLD.client);
END;
CREATE TRIGGER native_consent_changed AFTER UPDATE ON group_send_grants BEGIN
    DELETE FROM native_writers WHERE generation=OLD.generation AND client=OLD.client;
END;
";

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::Unauthenticated)
}

fn digest(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}

fn permitted(hosted: &Hosted, client: &str, groups: &[String]) -> bool {
    hosted.config.registered_clients.contains(client)
        && hosted.config.writer_enabled(client)
        && !groups.is_empty()
        && groups
            .iter()
            .all(|group| hosted.config.group_send_allowed(client, group))
}

/// Verify durable consent against this boot's configuration before serving.
/// Increment revisions even on suspension so no stale code or grant can
/// silently become valid again after an operator changes the ceiling.
pub(in crate::service) async fn recover(hosted: &Hosted) -> Result<(), ApiError> {
    let mut allowed = std::collections::BTreeMap::new();
    for (client, groups) in &hosted.config.group_text_clients {
        if hosted.config.writer_enabled(client) && hosted.config.registered_clients.contains(client)
        {
            let effective: Vec<_> = groups
                .iter()
                .filter(|group| hosted.config.group_send_allowed(client, group))
                .collect();
            allowed.insert(client, effective);
        }
    }
    let encoded =
        serde_json::to_string(&allowed).map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
    let db = hosted.store.db.lock().await;
    // Additive for direct-mode roots created before persistent sign-in. A client
    // that only has a writer grant knows the generation but has no login seed.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_login (
            generation TEXT NOT NULL REFERENCES generations(id) ON DELETE CASCADE,
            client TEXT NOT NULL,
            seed TEXT NOT NULL CHECK(length(seed)=43),
            PRIMARY KEY(generation,client)
        ) STRICT;
        CREATE TRIGGER IF NOT EXISTS native_login_end AFTER UPDATE OF state ON generations
        WHEN OLD.state='active' AND NEW.state!='active' BEGIN
            DELETE FROM native_login WHERE generation=OLD.id;
        END;",
    )
    .await
    .map_err(db_failure)?;
    db.execute(
        "WITH allowed AS MATERIALIZED (
            SELECT c.key AS client, g.value AS group_ref FROM json_each(?1) c, json_each(c.value) g
         )
         UPDATE group_send_grants AS consent SET revision=revision+1, group_refs='[]'
         WHERE consent.group_refs!='[]' AND (
             NOT EXISTS (SELECT 1 FROM native_writers w JOIN generations a ON a.id=w.generation
                         WHERE w.generation=consent.generation AND w.client=consent.client
                           AND w.revision=consent.revision AND w.issued_at<=?2 AND w.expires_at>?2
                           AND a.state='active' AND a.issuer=?3 AND a.telegram_id>0
                           AND a.subject=CAST(a.telegram_id AS TEXT))
             OR EXISTS (SELECT 1 FROM json_each(consent.group_refs) requested
                        WHERE NOT EXISTS (SELECT 1 FROM allowed
                            WHERE allowed.client=consent.client AND allowed.group_ref=requested.value))
         )",
        params![encoded, integer(unix_now()?)?, DIRECT_ISSUER],
    )
    .await
    .map_err(db_failure)?;
    Ok(())
}

// One stable binding per consenting backend and active generation. Repeat
// sign-in must not displace an earlier browser attached to this connection.
pub(super) async fn bind_session(
    hosted: &Hosted,
    client: &str,
    generation: &str,
) -> Result<String, ApiError> {
    hosted
        .store
        .db
        .lock()
        .await
        .execute(
            "INSERT INTO native_login(generation,client,seed) VALUES (?1,?2,?3)
             ON CONFLICT(generation,client) DO NOTHING",
            params![generation, client, random_value()?],
        )
        .await
        .map_err(db_failure)?;
    login_binding(hosted, client, generation)
        .await?
        .ok_or_else(invalid)
}

pub(super) async fn login_binding(
    hosted: &Hosted,
    client: &str,
    generation: &str,
) -> Result<Option<String>, ApiError> {
    let db = hosted.store.db.lock().await;
    let mut rows = db
        .query(
            "SELECT seed FROM native_login WHERE generation=?1 AND client=?2",
            params![generation, client],
        )
        .await
        .map_err(db_failure)?;
    let Some(row) = rows.next().await.map_err(db_failure)? else {
        return Ok(None);
    };
    let seed: String = row.get(0).map_err(db_failure)?;
    Ok(Some(URL_SAFE_NO_PAD.encode(digest(&seed))))
}

/// Match a retained connection locally, without verifying or revoking a login.
pub(super) async fn bound_generation(
    hosted: &Hosted,
    client: &str,
    subject: &str,
    binding: &str,
) -> Result<Option<AccountGeneration>, ApiError> {
    let Some(generation) = hosted.store.active(DIRECT_ISSUER, subject).await? else {
        return Ok(None);
    };
    let matched = login_binding(hosted, client, generation.id())
        .await?
        .is_some_and(|expected| same_token(&expected, binding));
    Ok(matched.then_some(generation))
}

pub(super) async fn session_status(
    hosted: &Hosted,
    client: &str,
    subject: &str,
    binding: &str,
    verify: impl AsyncFnOnce(&Hosted, &str, &AccountGeneration) -> Result<bool, ApiError>,
) -> Result<bool, ApiError> {
    let Some(generation) = bound_generation(hosted, client, subject, binding).await? else {
        return Ok(false);
    };
    // No database or transition lock spans the live self lookup. Temporary
    // transport failures leave the binding intact for a later check.
    let status = verify(hosted, subject, &generation).await;
    let _transition = hosted.transition.lock().await;
    if matches!(status, Ok(false)) {
        hosted
            .store
            .db
            .lock()
            .await
            .execute(
                "DELETE FROM native_login WHERE generation=?1",
                [generation.id()],
            )
            .await
            .map_err(db_failure)?;
        return Ok(false);
    }
    // Unlink can also cancel account opening. Report the lost binding even
    // when the live lookup failed, and preserve errors for a current binding.
    if bound_generation(hosted, client, subject, binding)
        .await?
        .as_ref()
        != Some(&generation)
    {
        return Ok(false);
    }
    status
}

#[derive(Serialize)]
pub(in crate::service) struct WriterTokens {
    scope: &'static str,
    sending_enabled: bool,
    telegram_user_id: String,
    #[serde(flatten)]
    grant: GroupSendGrant,
    access_token: String,
    token_type: &'static str,
    refresh_token: String,
    expires_in: u64,
}

impl WriterTokens {
    fn try_new(subject: String, grant: GroupSendGrant, remaining: u64) -> Result<Self, ApiError> {
        Ok(Self {
            scope: "telegram.group_send",
            sending_enabled: true,
            telegram_user_id: subject,
            grant,
            access_token: random_value()?,
            token_type: "Bearer",
            refresh_token: random_value()?,
            expires_in: ACCESS_SECONDS.min(remaining),
        })
    }
}

/// Caller holds the same transition lock as owner decisions and final dispatch.
pub(in crate::service) async fn issue(
    hosted: &Hosted,
    client: &str,
    subject: &str,
    grant: &GroupSendGrant,
) -> Result<WriterTokens, ApiError> {
    if !permitted(hosted, client, &grant.group_refs) {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    let generation = hosted
        .store
        .active(DIRECT_ISSUER, subject)
        .await?
        .ok_or_else(invalid)?;
    let (current, id) = hosted
        .store
        .load_group_send_grant(&generation, client)
        .await?;
    if current != *grant || id.is_none_or(|id| id <= 0 || id.to_string() != subject) {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    let tokens = WriterTokens::try_new(subject.to_owned(), current, FAMILY_SECONDS)?;
    let db = hosted.store.db.lock().await;
    let now = unix_now()?;
    let expires = now.checked_add(FAMILY_SECONDS).ok_or_else(invalid)?;
    db.execute(
        "INSERT OR REPLACE INTO native_writers
         (generation,client,revision,issued_at,expires_at,access_digest,refresh_digest)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            generation.id(),
            client,
            integer(grant.revision)?,
            integer(now)?,
            integer(expires)?,
            digest(&tokens.access_token),
            digest(&tokens.refresh_token)
        ],
    )
    .await
    .map_err(db_failure)?;
    Ok(tokens)
}

struct Binding {
    subject: String,
    client: String,
    grant: GroupSendGrant,
    access_until: u64,
    family_until: u64,
    rotations: i64,
}

enum Credential<'a> {
    Access(&'a [u8]),
    Refresh(&'a [u8], &'a str),
}

// Only the durable, currently active account can supply the subject. Joining
// the exact revision prevents a refresh from inheriting changed permissions.
async fn binding(hosted: &Hosted, credential: Credential<'_>) -> Result<Binding, ApiError> {
    let (hash, client) = match credential {
        Credential::Access(hash) => (hash, None),
        Credential::Refresh(hash, client) => (hash, Some(client)),
    };
    let db = hosted.store.db.lock().await;
    let mut rows = db
        .query(
            "SELECT a.subject,w.client,w.generation,w.revision,g.group_refs,
                w.issued_at,w.expires_at,w.rotations
         FROM native_writers w
         JOIN generations a ON a.id=w.generation
         JOIN group_send_grants g ON g.generation=w.generation
                                   AND g.client=w.client AND g.revision=w.revision
         WHERE a.state='active' AND a.issuer=?1 AND a.telegram_id>0
           AND a.subject=CAST(a.telegram_id AS TEXT)
           AND ((?3 IS NULL AND w.access_digest=?2)
                OR (w.client=?3 AND w.refresh_digest=?2))",
            params![DIRECT_ISSUER, hash.to_vec(), client],
        )
        .await
        .map_err(db_failure)?;
    let row = rows.next().await.map_err(db_failure)?.ok_or_else(invalid)?;
    let now = unix_now()?;
    let issued_at: u64 = row.get(5).map_err(db_failure)?;
    let family_until: u64 = row.get(6).map_err(db_failure)?;
    let access_until = issued_at.saturating_add(ACCESS_SECONDS).min(family_until);
    if now < issued_at || now >= family_until || (client.is_none() && now >= access_until) {
        return Err(invalid());
    }
    let client: String = row.get(1).map_err(db_failure)?;
    let groups: Vec<String> = serde_json::from_str(&row.get::<String>(4).map_err(db_failure)?)
        .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
    if !permitted(hosted, &client, &groups) {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    Ok(Binding {
        subject: row.get(0).map_err(db_failure)?,
        client,
        grant: GroupSendGrant {
            generation: row.get(2).map_err(db_failure)?,
            revision: row.get(3).map_err(db_failure)?,
            group_refs: groups,
        },
        access_until,
        family_until,
        rotations: row.get(7).map_err(db_failure)?,
    })
}

pub(in crate::service) async fn refresh(
    hosted: &Hosted,
    client: &str,
    token: &str,
) -> Result<WriterTokens, ApiError> {
    let hash = digest(token);
    let _guard = hosted.transition.lock().await;
    // A racing exchange waits here until the first rotation is durable,
    // then destroys the winning credentials before returning a refusal.
    let replay = hosted
        .store
        .db
        .lock()
        .await
        .execute(
            "UPDATE group_send_grants SET revision=revision+1, group_refs='[]'
         WHERE client=?1 AND generation=(
             SELECT generation FROM native_spent WHERE client=?1 AND refresh_digest=?2)",
            params![client, hash.clone()],
        )
        .await
        .map_err(db_failure)?;
    if replay != 0 {
        return Err(invalid());
    }
    let current = binding(hosted, Credential::Refresh(&hash, client)).await?;
    if current.rotations >= ROTATION_LIMIT {
        return Err(ApiError::new(ErrorCode::RateLimited));
    }
    let db = hosted.store.db.lock().await;
    let now = unix_now()?;
    let remaining = current
        .family_until
        .checked_sub(now)
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let tokens = WriterTokens::try_new(current.subject, current.grant, remaining)?;
    let changed = db
        .execute(
            "UPDATE native_writers SET issued_at=?1, access_digest=?2, refresh_digest=?3,
                                   rotations=rotations+1
         WHERE refresh_digest=?4 AND client=?5 AND issued_at<=?1 AND expires_at>?1",
            params![
                integer(now)?,
                digest(&tokens.access_token),
                digest(&tokens.refresh_token),
                hash,
                client
            ],
        )
        .await
        .map_err(db_failure)?;
    if changed != 1 {
        return Err(invalid());
    }
    Ok(tokens)
}

pub(in crate::service) async fn revoke(
    hosted: &Hosted,
    client: &str,
    token: &str,
) -> Result<(), ApiError> {
    let _guard = hosted.transition.lock().await;
    hosted
        .store
        .db
        .lock()
        .await
        .execute(
            "UPDATE group_send_grants SET revision=revision+1, group_refs='[]'
         WHERE client=?1 AND generation IN (
            SELECT generation FROM native_writers
            WHERE client=?1 AND (access_digest=?2 OR refresh_digest=?2)
            UNION ALL
            SELECT generation FROM native_spent
            WHERE client=?1 AND (access_digest=?2 OR refresh_digest=?2)
         )",
            params![client, digest(token)],
        )
        .await
        .map_err(db_failure)?;
    Ok(())
}

/// Only the digest and immutable binding travel with the worker. Each final
/// gate looks up that digest again while it owns the transition lock.
#[derive(Clone)]
pub(in crate::service) struct AccessProof {
    hash: Vec<u8>,
    generation: String,
    revision: u64,
}

impl AccessProof {
    pub(in crate::service) async fn verify(
        hosted: &Hosted,
        headers: &HeaderMap,
    ) -> Result<(VerifiedIdentity, Self), ApiError> {
        let (kind, token) = single_header(headers, header::AUTHORIZATION)
            .and_then(|header| header.split_once(' '))
            .ok_or_else(invalid)?;
        if !kind.eq_ignore_ascii_case("Bearer")
            || token.len() != 43
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(invalid());
        }
        let hash = digest(token);
        let binding = binding(hosted, Credential::Access(&hash)).await?;
        let identity = VerifiedIdentity::native(
            &binding.subject,
            &binding.client,
            Scope::GroupSend,
            binding.access_until,
        );
        Ok((
            identity,
            Self {
                hash,
                generation: binding.grant.generation,
                revision: binding.grant.revision,
            },
        ))
    }

    pub(in crate::service) fn matches_generation(&self, generation: &AccountGeneration) -> bool {
        self.generation == generation.id()
    }

    pub(in crate::service) async fn revalidate(
        &self,
        hosted: &Hosted,
        identity: &VerifiedIdentity,
    ) -> Result<(), ApiError> {
        let current = binding(hosted, Credential::Access(&self.hash)).await?;
        if current.subject != identity.principal().subject()
            || current.client != identity.client_id()
            || current.grant.generation != self.generation
            || current.grant.revision != self.revision
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
