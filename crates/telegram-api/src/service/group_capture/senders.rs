//! Passive sender profiles for one account generation's capture worker.

use crate::contracts::groups::{Author, AuthorKind};
use grammers_client::tl;
use std::collections::{HashMap, VecDeque};
use telegram_core::telegram::types::PeerNamespace;

const MAX_PROFILES: usize = 4096;
type PeerKey = (PeerNamespace, i64);
type Profiles = HashMap<PeerKey, Profile>;

#[derive(Clone)]
pub(super) struct Profile {
    kind: AuthorKind,
    name: Option<String>,
    username: Option<String>,
    name_source: NameSource,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum NameSource {
    Minimal,
    Full,
    SavedContact,
}

#[derive(Default)]
pub(super) struct SenderProfiles {
    known: Profiles,
    insertion_order: VecDeque<PeerKey>,
}

pub(super) struct BatchProfiles<'a> {
    previous: &'a Profiles,
    pub(super) observed: Profiles,
}

impl SenderProfiles {
    pub(super) fn batch(
        &self,
        users: &[tl::enums::User],
        chats: &[tl::enums::Chat],
    ) -> BatchProfiles<'_> {
        // Resolve against the entire envelope before applying the cross-batch capacity limit.
        let mut batch = BatchProfiles {
            previous: &self.known,
            observed: Profiles::new(),
        };
        for user in users {
            if let tl::enums::User::User(user) = user {
                let key = (PeerNamespace::User, user.id);
                let profile = Profile::user(user, batch.get(&key));
                batch.observed.insert(key, profile);
            }
        }
        for chat in chats {
            if let Some((key, profile)) = Profile::chat(chat) {
                batch.observed.insert(key, profile);
            }
        }
        batch
    }

    pub(super) fn remember(&mut self, observed: Profiles) {
        for (key, profile) in observed {
            if self.known.insert(key, profile).is_none() {
                self.insertion_order.push_back(key);
            }
            if self.known.len() > MAX_PROFILES
                && let Some(oldest) = self.insertion_order.pop_front()
            {
                self.known.remove(&oldest);
            }
        }
    }
}

impl BatchProfiles<'_> {
    fn get(&self, key: &PeerKey) -> Option<&Profile> {
        self.observed.get(key).or_else(|| self.previous.get(key))
    }

    pub(super) fn rename(&mut self, update: &tl::types::UpdateUserName) {
        let key = (PeerNamespace::User, update.user_id);
        let previous = self.get(&key);
        let (name, name_source) = match previous {
            Some(contact) if contact.name_source == NameSource::SavedContact => {
                (contact.name.clone(), NameSource::SavedContact)
            }
            _ => (
                user_name(&update.first_name, &update.last_name),
                NameSource::Full,
            ),
        };
        let profile = Profile {
            kind: previous.map_or(AuthorKind::Unknown, |p| p.kind),
            name,
            username: active_username(None, &update.usernames),
            name_source,
        };
        self.observed.insert(key, profile);
    }

    pub(super) fn author(&self, from: Option<&tl::enums::Peer>) -> Author {
        let key = match from {
            Some(tl::enums::Peer::User(peer)) => Some((PeerNamespace::User, peer.user_id)),
            Some(tl::enums::Peer::Chat(peer)) => Some((PeerNamespace::Chat, peer.chat_id)),
            Some(tl::enums::Peer::Channel(peer)) => Some((PeerNamespace::Channel, peer.channel_id)),
            None => None,
        }
        .filter(|(_, id)| *id > 0);
        let profile = key.and_then(|key| self.get(&key));
        let kind = match key {
            Some((PeerNamespace::Chat | PeerNamespace::Channel, _)) => AuthorKind::Chat,
            _ => profile.map_or(AuthorKind::Unknown, |p| p.kind),
        };
        let username = profile.and_then(|p| p.username.clone());
        let display_name = profile
            .and_then(|p| p.name.clone())
            .or_else(|| username.clone())
            // The existing GroupAuthor contract requires a string for classified users.
            .or_else(|| (kind == AuthorKind::User).then(String::new));
        Author {
            kind,
            user_id: key.and_then(|(namespace, id)| {
                (namespace == PeerNamespace::User).then(|| id.to_string())
            }),
            display_name,
            username,
        }
    }
}

impl Profile {
    fn user(user: &tl::types::User, previous: Option<&Self>) -> Self {
        let kind = if user.bot {
            AuthorKind::Bot
        } else {
            AuthorKind::User
        };
        // Telegram's min user supplies names only in the absence of a full user.
        if user.min
            && let Some(full) = previous.filter(|p| p.name_source != NameSource::Minimal)
        {
            return Self {
                kind,
                ..full.clone()
            };
        }
        Self {
            kind,
            name: user_name(
                user.first_name.as_deref().unwrap_or_default(),
                user.last_name.as_deref().unwrap_or_default(),
            ),
            username: active_username(
                user.username.as_deref(),
                user.usernames.as_deref().unwrap_or_default(),
            ),
            name_source: if user.min {
                NameSource::Minimal
            } else if user.contact {
                NameSource::SavedContact
            } else {
                NameSource::Full
            },
        }
    }

    fn chat(chat: &tl::enums::Chat) -> Option<(PeerKey, Self)> {
        use tl::enums::Chat;
        let (key, title, username) = match chat {
            Chat::Empty(_) => return None,
            Chat::Chat(c) => ((PeerNamespace::Chat, c.id), &c.title, None),
            Chat::Forbidden(c) => ((PeerNamespace::Chat, c.id), &c.title, None),
            Chat::Channel(c) => (
                (PeerNamespace::Channel, c.id),
                &c.title,
                active_username(
                    c.username.as_deref(),
                    c.usernames.as_deref().unwrap_or_default(),
                ),
            ),
            Chat::ChannelForbidden(c) => ((PeerNamespace::Channel, c.id), &c.title, None),
            Chat::Community(c) => ((PeerNamespace::Channel, c.id), &c.title, None),
            Chat::CommunityForbidden(c) => ((PeerNamespace::Channel, c.id), &c.title, None),
        };
        Some((
            key,
            Self {
                kind: AuthorKind::Chat,
                name: Some(title.clone()),
                username,
                name_source: NameSource::Full,
            },
        ))
    }
}

fn user_name(first: &str, last: &str) -> Option<String> {
    match (first, last) {
        ("", "") => None,
        (name, "") | ("", name) => Some(name.to_owned()),
        _ => Some(format!("{first} {last}")),
    }
}

fn active_username(primary: Option<&str>, handles: &[tl::enums::Username]) -> Option<String> {
    primary
        .filter(|name| !name.is_empty())
        .or_else(|| {
            handles
                .iter()
                .find_map(|tl::enums::Username::Username(handle)| {
                    (handle.active && !handle.expired && !handle.username.is_empty())
                        .then_some(handle.username.as_str())
                })
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use telegram_core::test_helpers::raw_tl_user;

    #[test]
    fn entire_batch_is_available_before_history_is_bounded() {
        let mut cache = SenderProfiles::default();
        let first = raw_tl_user(1, Some("First"), None, None).into();
        let observed = cache.batch(&[first], &[]).observed;
        cache.remember(observed);

        let last = i64::try_from(MAX_PROFILES).unwrap() + 2;
        let users: Vec<_> = (2..=last)
            .map(|id| raw_tl_user(id, Some("Current"), None, None).into())
            .collect();
        let batch = cache.batch(&users, &[]);
        let peer = |user_id| tl::types::PeerUser { user_id }.into();
        for id in 1..=last {
            let expected = if id == 1 { "First" } else { "Current" };
            assert_eq!(
                batch.author(Some(&peer(id))).display_name.as_deref(),
                Some(expected)
            );
        }
        let observed = batch.observed;
        cache.remember(observed);
        assert_eq!(cache.known.len(), MAX_PROFILES);
        assert_eq!(cache.insertion_order.len(), MAX_PROFILES);
        let evicted = cache.batch(&[], &[]).author(Some(&peer(1)));
        assert!(evicted.kind == AuthorKind::Unknown);
        assert_eq!(evicted.user_id.as_deref(), Some("1"));
        assert!(evicted.display_name.is_none());
    }
}
