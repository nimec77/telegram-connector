//! Session-local public name resolution and single-target membership evidence.
//! No dialogs, participant lists, messages or peer-cache writes.

use super::TelegramClient;
use crate::error::Error;
use crate::telegram::timeout::with_timeout;
use crate::telegram::types::Username;
use grammers_client::InvocationError;
use grammers_client::tl::{self, Deserializable as _};
use grammers_session::Session as _;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};

/// Evidence from the retained account. Only the first two variants establish membership.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MembershipEvidence {
    /// A complete row identifies the owner as joined.
    Member,
    /// Telegram confirmed the owner is outside this group.
    NotMember,
    /// No usable reference to the configured peer was available.
    UnresolvedPeer,
    /// A public name or response pointed at the wrong target.
    TargetMismatch,
    /// The account could not access the target.
    AccessDenied,
    /// The response was incomplete or contradictory.
    Inconclusive,
}

impl TelegramClient {
    // Every read spends exactly one admission. The default grammers invoke
    // policy can retry I/O or sleep through a flood response without admission.
    pub(super) async fn read_once<R: tl::RemoteCall>(
        &self,
        request: &R,
    ) -> Result<R::Return, InvocationError> {
        let dc = self
            .session
            .home_dc_id()
            .map_err(|_| InvocationError::Dropped("Account unavailable"))?;
        let bytes = self.send_adapter.submit(dc, request.to_bytes()).await?;
        Ok(R::Return::from_bytes(&bytes)?)
    }

    /// Check the signed-in owner's membership of a pinned supergroup. An optional
    /// public username must resolve to that precise peer in this session.
    /// The caller admits the optional resolution before calling. The membership
    /// admission runs only when a membership RPC will be attempted. Each RPC
    /// has its own resolution timeout.
    ///
    /// # Errors
    /// Returns validation, authorization, admission, timeout or upstream failures.
    pub async fn supergroup_membership_evidence(
        &self,
        id: i64,
        username: Option<&Username>,
        admit_membership: impl AsyncFnOnce() -> Result<(), Error>,
    ) -> Result<MembershipEvidence, Error> {
        let peer = supergroup_id(id, username)?;
        let reference = if let Some(name) = username {
            let reply = with_timeout(
                "resolve_group_username",
                self.timeouts.resolve_secs,
                async { Ok(self.resolve_group_name(name.as_str()).await) },
            )
            .await?;
            let resolved = match reply {
                Ok(data) => data,
                Err(error) => return classify(error, false),
            };
            match verified_reference(peer, name.as_str(), &resolved) {
                Ok((reference, _)) => reference,
                Err(evidence) => return Ok(evidence),
            }
        } else {
            self.group_reference(peer).await?
        };
        admit_membership().await?;
        self.probe_reference(reference, username).await
    }

    /// Probe an unmapped supergroup before optional chat-list discovery.
    /// The caller admits one read. Only an unresolved or inaccessible target
    /// actually probed without an access hash returns `None` for discovery.
    ///
    /// # Errors
    /// Returns invalid ID, session, upstream, rate or timeout errors.
    pub async fn probe_unmapped_supergroup(
        &self,
        id: i64,
    ) -> Result<Option<MembershipEvidence>, Error> {
        let reference = self.group_reference(supergroup_id(id, None)?).await?;
        let evidence = self.probe_reference(reference, None).await?;
        // A concurrent owner list can populate the cache while the request
        // is in flight. Base the choice on the actual outgoing reference.
        Ok(match evidence {
            MembershipEvidence::UnresolvedPeer | MembershipEvidence::AccessDenied
                if reference.auth.hash() == 0 =>
            {
                None
            }
            other => Some(other),
        })
    }

    async fn group_reference(&self, peer: PeerId) -> Result<PeerRef, Error> {
        Ok(self
            .session
            .peer_ref(peer)
            .await
            .map_err(|_| Error::TelegramApi("Peer storage unavailable".into()))?
            .unwrap_or_else(|| peer.to_ambient_ref()))
    }

    async fn probe_reference(
        &self,
        reference: PeerRef,
        username: Option<&Username>,
    ) -> Result<MembershipEvidence, Error> {
        let reply = with_timeout(
            "check_group_membership",
            self.timeouts.resolve_secs,
            async { Ok(self.read_group(reference).await) },
        )
        .await?;
        match reply {
            Ok(chats) => Ok(observe(reference, username.map(Username::as_str), chats)),
            // The cache identifies the channel namespace but loses its
            // subtype. Only a freshly resolved supergroup proves the type.
            Err(error) => classify(error, username.is_some()),
        }
    }

    pub(super) async fn resolve_group_name(
        &self,
        name: &str,
    ) -> Result<tl::enums::contacts::ResolvedPeer, InvocationError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = &self.metadata_fixture {
            return fixture.resolve_group_name(name);
        }
        // The high-level resolve_username builds a peer map before the target
        // can be checked. Inspect the raw reply and never retain its extra data.
        self.read_once(&tl::functions::contacts::ResolveUsername {
            username: name.to_owned(),
            referer: None,
        })
        .await
    }

    pub(super) async fn read_group(
        &self,
        target: PeerRef,
    ) -> Result<tl::enums::messages::Chats, InvocationError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = &self.metadata_fixture {
            if target.auth.hash() == 0
                && target
                    .id
                    .bare_id()
                    .is_some_and(|id| fixture.cold_group_ids.contains(&id))
            {
                return Err(InvocationError::Rpc(grammers_mtsender::RpcError {
                    code: 400,
                    name: "CHANNEL_INVALID".into(),
                    value: None,
                    caused_by: None,
                }));
            }
            fixture.wait_for_group_probe().await;
            return Ok(fixture.group_rows(target.id));
        }
        self.read_once(&tl::functions::channels::GetChannels {
            id: vec![target.into()],
        })
        .await
    }
}

pub(super) fn supergroup_id(id: i64, username: Option<&Username>) -> Result<PeerId, Error> {
    // Validate before converting to the SDK's encoded peer ID.
    if !(1..=997_852_516_352).contains(&id) {
        return Err(Error::InvalidInput("Invalid supergroup".into()));
    }
    if username.is_some_and(|name| !Username::is_valid_shape(name.as_str())) {
        return Err(Error::InvalidInput("Invalid group username".into()));
    }
    PeerId::channel(id).ok_or_else(|| Error::InvalidInput("Invalid supergroup".into()))
}

pub(super) fn classify(
    error: InvocationError,
    verified_peer: bool,
) -> Result<MembershipEvidence, Error> {
    use MembershipEvidence as Evidence;
    match error {
        InvocationError::Rpc(r) if r.code == 401 || r.name == "AUTH_KEY_DUPLICATED" => {
            Err(Error::Auth("Session unavailable".into()))
        }
        InvocationError::Rpc(r) if r.code == 420 => Err(Error::RateLimit {
            retry_after_seconds: u64::from(r.value.unwrap_or(1).max(1)),
            detail: String::new(),
        }),
        InvocationError::Rpc(r)
            if r.code == 400 && r.name == "USER_NOT_PARTICIPANT" && verified_peer =>
        {
            Ok(Evidence::NotMember)
        }
        InvocationError::Rpc(r) if !(400..500).contains(&r.code) => {
            Err(Error::TelegramApi("Membership lookup unavailable".into()))
        }
        e if e.is("CHANNEL_PRIVATE")
            || e.is("CHAT_ADMIN_REQUIRED")
            || e.is("USER_BANNED_IN_CHANNEL") =>
        {
            Ok(Evidence::AccessDenied)
        }
        e if e.is("CHANNEL_INVALID")
            || e.is("PEER_ID_INVALID")
            || e.is("CHAT_ID_INVALID")
            || e.is("USERNAME_NOT_OCCUPIED")
            || e.is("USERNAME_INVALID")
            || e.is("USER_NOT_PARTICIPANT") =>
        {
            Ok(Evidence::UnresolvedPeer)
        }
        _ => Err(Error::TelegramApi("Membership lookup unavailable".into())),
    }
}

pub(super) fn matching_group<'a>(
    chats: &'a [tl::enums::Chat],
    peer: PeerId,
    name: Option<&str>,
) -> Result<&'a tl::types::Channel, MembershipEvidence> {
    use MembershipEvidence as Evidence;
    use tl::enums::Chat;
    let group = match chats {
        [Chat::Channel(group)]
            if Some(group.id) == peer.bare_id()
                && group.megagroup
                && !group.broadcast
                && !group.monoforum =>
        {
            group
        }
        [Chat::ChannelForbidden(group)] if Some(group.id) == peer.bare_id() => {
            return Err(Evidence::AccessDenied);
        }
        [_] => return Err(Evidence::TargetMismatch),
        _ => return Err(Evidence::Inconclusive),
    };
    if group.min {
        return Err(Evidence::Inconclusive);
    }
    if let Some(name) = name {
        let primary = group
            .username
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name));
        let alternate = group
            .usernames
            .iter()
            .flatten()
            .any(|tl::enums::Username::Username(u)| {
                u.active && !u.expired && u.username.eq_ignore_ascii_case(name)
            });
        if !primary && !alternate {
            return Err(Evidence::TargetMismatch);
        }
    }
    Ok(group)
}

pub(super) fn verified_reference<'a>(
    peer: PeerId,
    name: &str,
    resolved: &'a tl::enums::contacts::ResolvedPeer,
) -> Result<(PeerRef, &'a tl::types::Channel), MembershipEvidence> {
    let tl::enums::contacts::ResolvedPeer::Peer(row) = resolved;
    if !matches!(&row.peer, tl::enums::Peer::Channel(c) if Some(c.channel_id) == peer.bare_id()) {
        return Err(MembershipEvidence::TargetMismatch);
    }
    let group = matching_group(&row.chats, peer, Some(name))?;
    let hash = group
        .access_hash
        .filter(|h| *h != 0)
        .ok_or(MembershipEvidence::UnresolvedPeer)?;
    Ok((
        PeerRef {
            id: peer,
            auth: PeerAuth::from_hash(hash),
        },
        group,
    ))
}

fn observe(
    target: PeerRef,
    name: Option<&str>,
    chats: tl::enums::messages::Chats,
) -> MembershipEvidence {
    use MembershipEvidence as Evidence;
    use tl::enums::messages::Chats;
    let rows = match chats {
        Chats::Chats(r) => r.chats,
        Chats::Slice(r) if r.count == 1 => r.chats,
        Chats::Slice(_) => return Evidence::Inconclusive,
    };
    if rows.is_empty() && target.auth.hash() == 0 {
        return Evidence::UnresolvedPeer;
    }
    let group = match matching_group(&rows, target.id, name) {
        Ok(group) => group,
        Err(reason) => return reason,
    };
    if let Some(hash) = group.access_hash
        && target.auth.hash() != 0
        && hash != target.auth.hash()
    {
        return Evidence::Inconclusive;
    }
    if group.left {
        Evidence::NotMember
    } else {
        Evidence::Member
    }
}

#[cfg(test)]
#[path = "tests/ops_memberships.rs"]
mod tests;
