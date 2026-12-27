//! Authoritative membership reads for basic groups and supergroups.

use super::TelegramClient;
use super::stream_source::stream_rpc_error;
use crate::error::Error;
use crate::telegram::timeout::with_timeout;
use grammers_client::{InvocationError, tl};
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerKind};

#[derive(Clone, Copy)]
enum GroupKind {
    Basic,
    Supergroup,
}

/// Current membership and group metadata from the same Telegram observation.
pub enum GroupMembership {
    /// Telegram confirms membership and supplies the current group title, which can be blank.
    Joined { title: String },
    /// Telegram confirms the account cannot read this group.
    NotJoined,
    /// The response cannot establish current membership.
    Inconclusive,
}

impl GroupMembership {
    fn is_joined(&self) -> Option<bool> {
        match self {
            Self::Joined { .. } => Some(true),
            Self::NotJoined => Some(false),
            Self::Inconclusive => None,
        }
    }
}

impl TelegramClient {
    /// Check current membership for a Telegram basic group.
    ///
    /// # Errors
    /// Fails for an invalid ID, an unavailable session, or a Telegram timeout.
    /// The caller owns rate-limit and admission policy.
    pub async fn joined_basic_group(&self, id: i64) -> Result<bool, Error> {
        let peer = PeerId::chat(id).ok_or_else(invalid_group)?;
        Ok(self.group_membership(peer).await? == Some(true))
    }

    /// Sample the account-wide Telegram update position after confirming basic-group membership.
    /// Both reads share one resolution deadline. Returns `None` when the group is unavailable.
    ///
    /// # Errors
    /// Returns an invalid ID, session, timeout or upstream failure. The caller owns admission.
    pub async fn recording_basic_group_pts(&self, id: i64) -> Result<Option<i32>, Error> {
        with_timeout(
            "recording_basic_group_pts",
            self.timeouts.resolve_secs,
            async {
                if !self.joined_basic_group(id).await? {
                    return Ok(None);
                }
                #[cfg(any(test, feature = "test-support"))]
                if self.metadata_fixture.is_some() {
                    return Ok(Some(100));
                }
                let tl::enums::updates::State::State(state) = self
                    .client
                    .invoke(&tl::functions::updates::GetState {})
                    .await
                    .map_err(stream_rpc_error)?;
                Ok(Some(state.pts))
            },
        )
        .await
    }

    /// Check current membership for a Telegram supergroup.
    ///
    /// # Errors
    /// Fails for an invalid ID, an unavailable session, or a Telegram timeout.
    /// The caller owns rate-limit and admission policy.
    pub async fn joined_supergroup(&self, id: i64) -> Result<bool, Error> {
        let peer = PeerId::channel(id).ok_or_else(invalid_group)?;
        Ok(self.group_membership(peer).await? == Some(true))
    }

    /// Inspect a basic group's or supergroup's current membership.
    ///
    /// Returns `Some(false)` for confirmed inaccessibility and `None` for
    /// inconclusive Telegram evidence. The caller owns rate-limit policy.
    ///
    /// # Errors
    /// Returns an invalid peer, session, upstream, or timeout error.
    pub async fn group_membership(&self, peer: PeerId) -> Result<Option<bool>, Error> {
        Ok(self.group_membership_details(peer).await?.is_joined())
    }

    /// Inspect current membership and the joined group's title in a single membership probe.
    /// The caller owns rate-limit policy.
    ///
    /// # Errors
    /// Returns an invalid peer, session, upstream, or timeout error.
    pub async fn group_membership_details(&self, peer: PeerId) -> Result<GroupMembership, Error> {
        let id = peer.bare_id().ok_or_else(invalid_group)?;
        let (kind, operation) = match peer.kind() {
            PeerKind::Chat => (GroupKind::Basic, "joined_basic_group"),
            PeerKind::Channel => (GroupKind::Supergroup, "joined_supergroup"),
            PeerKind::User => return Err(invalid_group()),
        };
        with_timeout(operation, self.timeouts.resolve_secs, async {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(fixture) = &self.metadata_fixture {
                fixture.wait_for_group_probe().await;
                return Ok(membership_evidence(&fixture.dialogs, id, kind));
            }
            let result = match kind {
                GroupKind::Basic => {
                    self.client
                        .invoke(&tl::functions::messages::GetChats { id: vec![id] })
                        .await
                }
                GroupKind::Supergroup => {
                    let Some(channel) = self.group_input_channel(peer).await? else {
                        // No usable target for the authoritative membership RPC.
                        return Ok(GroupMembership::Inconclusive);
                    };
                    self.client
                        .invoke(&tl::functions::channels::GetChannels { id: vec![channel] })
                        .await
                }
            };
            // An invalid cached peer/access hash cannot establish membership loss.
            if result
                .as_ref()
                .is_err_and(|e| e.is("CHANNEL_INVALID") || e.is("CHAT_ID_INVALID"))
            {
                return Ok(GroupMembership::Inconclusive);
            }
            Ok(
                group_rpc(result)?.map_or(GroupMembership::NotJoined, |chats| {
                    membership_evidence(chat_rows(&chats), id, kind)
                }),
            )
        })
        .await
    }

    /// Sample the Telegram channel update position for a currently joined supergroup.
    /// Returns `None` when the peer is unavailable or the full response denies membership.
    ///
    /// # Errors
    /// Returns an invalid ID, session, timeout or upstream failure. The caller owns admission.
    pub async fn joined_supergroup_pts(&self, id: i64) -> Result<Option<i32>, Error> {
        let peer_id = PeerId::channel(id).ok_or_else(invalid_group)?;
        with_timeout("joined_supergroup_pts", self.timeouts.resolve_secs, async {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(fixture) = &self.metadata_fixture {
                return Ok(
                    (membership_evidence(&fixture.dialogs, id, GroupKind::Supergroup).is_joined()
                        == Some(true))
                    .then_some(100),
                );
            }
            let Some(channel) = self.group_input_channel(peer_id).await? else {
                return Ok(None);
            };
            let result = self
                .client
                .invoke(&tl::functions::channels::GetFullChannel { channel })
                .await;
            let Some(tl::enums::messages::ChatFull::Full(result)) = group_rpc(result)? else {
                return Ok(None);
            };
            if membership_evidence(&result.chats, id, GroupKind::Supergroup).is_joined()
                != Some(true)
            {
                return Ok(None);
            }
            match result.full_chat {
                tl::enums::ChatFull::ChannelFull(channel) if channel.id == id => {
                    Ok(Some(channel.pts))
                }
                _ => Err(Error::TelegramApi("Group checkpoint unavailable".into())),
            }
        })
        .await
    }

    pub(super) async fn group_input_channel(
        &self,
        peer: PeerId,
    ) -> Result<Option<tl::enums::InputChannel>, Error> {
        if let Some(reference) = self
            .session
            .peer(peer)
            .await
            .map_err(|_| Error::TelegramApi("Group peer unavailable".into()))?
            .and_then(|entry| entry.auth())
        {
            return Ok(Some(
                grammers_session::types::PeerRef {
                    id: peer,
                    auth: reference,
                }
                .into(),
            ));
        }
        let mut dialogs = self.client.iter_dialogs();
        while let Some(dialog) = dialogs.next().await.map_err(stream_rpc_error)? {
            if dialog.peer().id() == peer {
                return dialog
                    .peer()
                    .to_ref()
                    .await
                    .map(|reference| reference.map(Into::into))
                    .map_err(|_| Error::TelegramApi("Group peer unavailable".into()));
            }
        }
        Ok(None)
    }
}

fn chat_rows(chats: &tl::enums::messages::Chats) -> &[tl::enums::Chat] {
    match chats {
        tl::enums::messages::Chats::Chats(result) => &result.chats,
        tl::enums::messages::Chats::Slice(result) => &result.chats,
    }
}

pub(super) fn joined_group(chat: &tl::enums::Chat) -> bool {
    match chat {
        tl::enums::Chat::Chat(raw) => !raw.left && !raw.deactivated && raw.migrated_to.is_none(),
        tl::enums::Chat::Channel(raw) => {
            raw.megagroup && !raw.broadcast && !raw.left && !raw.min && !raw.monoforum
        }
        _ => false,
    }
}

fn membership_evidence(chats: &[tl::enums::Chat], id: i64, kind: GroupKind) -> GroupMembership {
    use tl::enums::Chat;

    let mut observed = None;
    for chat in chats {
        let joined = match (kind, chat) {
            (GroupKind::Basic, Chat::Chat(raw)) if raw.id == id => joined_group(chat),
            (GroupKind::Basic, Chat::Empty(raw)) if raw.id == id => {
                return GroupMembership::Inconclusive;
            }
            (GroupKind::Basic, Chat::Forbidden(raw)) if raw.id == id => false,
            (GroupKind::Supergroup, Chat::Channel(raw)) if raw.id == id => {
                if raw.min {
                    return GroupMembership::Inconclusive;
                }
                joined_group(chat)
            }
            (GroupKind::Supergroup, Chat::ChannelForbidden(raw)) if raw.id == id => false,
            (GroupKind::Supergroup, Chat::Community(raw)) if raw.id == id => false,
            (GroupKind::Supergroup, Chat::CommunityForbidden(raw)) if raw.id == id => false,
            _ => continue,
        };
        if observed.is_some_and(|(previous, _)| previous != joined) {
            return GroupMembership::Inconclusive;
        }
        observed = Some((joined, chat));
    }
    match observed {
        Some((true, Chat::Chat(raw))) => GroupMembership::Joined {
            title: raw.title.clone(),
        },
        Some((true, Chat::Channel(raw))) => GroupMembership::Joined {
            title: raw.title.clone(),
        },
        Some((false, _)) => GroupMembership::NotJoined,
        _ => GroupMembership::Inconclusive,
    }
}

fn group_rpc<T>(response: Result<T, InvocationError>) -> Result<Option<T>, Error> {
    match response {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error.is("CHANNEL_PRIVATE")
                || error.is("CHANNEL_INVALID")
                || error.is("CHAT_ID_INVALID")
                || error.is("USER_NOT_PARTICIPANT") =>
        {
            Ok(None)
        }
        Err(error) => Err(stream_rpc_error(error)),
    }
}

fn invalid_group() -> Error {
    Error::InvalidInput("Invalid Telegram group ID".into())
}

#[cfg(test)]
mod tests {
    use super::tl;

    #[test]
    fn membership_evidence_distinguishes_incomplete_replies_from_loss() {
        use super::{GroupKind, membership_evidence};

        let mut group = crate::test_helpers::raw_tl_channel(42, "Group", None);
        group.megagroup = true;
        group.broadcast = false;
        let inspect = |rows: &[_]| membership_evidence(rows, 42, GroupKind::Supergroup).is_joined();
        assert_eq!(inspect(&[]), None);
        assert_eq!(inspect(&[group.clone().into()]), Some(true));
        group.min = true;
        assert_eq!(inspect(&[group.clone().into()]), None);
        group.min = false;
        group.left = true;
        let left = group.clone();
        assert_eq!(inspect(&[left.clone().into()]), Some(false));
        group.left = false;
        assert_eq!(inspect(&[group.into(), left.into()]), None);
    }

    #[tokio::test(start_paused = true)]
    async fn recording_boundary_times_out_when_telegram_does_not_reply() {
        let (client, _runner, _root) =
            crate::telegram::client::client_fixture::stalled_client().await;
        let start = tokio::time::Instant::now();
        let boundary = client.recording_basic_group_pts(42).await;
        assert!(matches!(boundary, Err(crate::error::Error::Timeout { .. })));
        assert_eq!(
            start.elapsed(),
            std::time::Duration::from_secs(client.timeouts.resolve_secs)
        );
    }

    #[tokio::test]
    async fn group_membership_keeps_colliding_ids_separate_and_rejects_left_groups() {
        use crate::telegram::client::client_fixture::stalled_client;
        use crate::telegram::client::metadata_fixture::MetadataFixture;

        let (mut client, _runner, _root) = stalled_client().await;
        let basic = tl::types::Chat {
            creator: false,
            left: false,
            deactivated: false,
            call_active: false,
            call_not_empty: false,
            noforwards: false,
            id: 42,
            title: "Basic group".into(),
            photo: tl::enums::ChatPhoto::Empty,
            participants_count: 2,
            date: 0,
            version: 1,
            migrated_to: None,
            admin_rights: None,
            default_banned_rights: None,
        };
        let mut supergroup = crate::test_helpers::raw_tl_channel(42, "Supergroup", None);
        supergroup.broadcast = false;
        supergroup.megagroup = true;
        supergroup.left = true;
        client.set_metadata_fixture(MetadataFixture {
            dialogs: vec![basic.clone().into(), supergroup.clone().into()],
            ..MetadataFixture::default()
        });
        assert!(
            client
                .joined_basic_group(42)
                .await
                .expect("joined basic group")
        );
        assert!(!client.joined_supergroup(42).await.expect("left supergroup"));
        assert_eq!(
            client
                .recording_basic_group_pts(42)
                .await
                .expect("joined chat recording boundary"),
            Some(100),
        );
        assert_eq!(
            client
                .joined_supergroup_pts(42)
                .await
                .expect("left supergroup boundary"),
            None
        );

        supergroup.left = false;
        client.set_metadata_fixture(MetadataFixture {
            dialogs: vec![
                tl::types::Chat {
                    left: true,
                    ..basic
                }
                .into(),
                supergroup.into(),
            ],
            ..MetadataFixture::default()
        });
        assert!(
            !client
                .joined_basic_group(42)
                .await
                .expect("left basic group")
        );
        assert!(
            client
                .joined_supergroup(42)
                .await
                .expect("joined supergroup")
        );
        assert_eq!(
            client
                .recording_basic_group_pts(42)
                .await
                .expect("left chat boundary"),
            None,
        );
        assert_eq!(
            client
                .joined_supergroup_pts(42)
                .await
                .expect("joined supergroup recording boundary"),
            Some(100),
        );
    }
}
