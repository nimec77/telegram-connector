//! Passive sender profiles for one account generation's capture worker.

use crate::contracts::groups::{Author, AuthorKind};
use grammers_client::tl;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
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
    photo: PhotoState,
}

#[derive(Clone, Default)]
struct PhotoState {
    full: bool,
    // A new allocation invalidates old handles even if the same photo returns after removal.
    id: Option<Arc<i64>>,
}

impl PhotoState {
    fn update(&self, user: &tl::types::User) -> Self {
        if user.min && !user.apply_min_photo && self.full && !user.deleted {
            return self.clone();
        }
        let id = match &user.photo {
            Some(tl::enums::UserProfilePhoto::Photo(photo))
                if !user.deleted && !photo.personal && photo.photo_id != 0 && photo.dc_id > 0 =>
            {
                Some(match &self.id {
                    Some(old) if **old == photo.photo_id => Arc::clone(old),
                    _ => Arc::new(photo.photo_id),
                })
            }
            _ => None,
        };
        Self {
            full: self.full || !user.min,
            id,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum NameSource {
    Minimal,
    Full,
    SavedContact,
}

#[derive(Default)]
pub(super) struct SenderProfiles {
    pub(super) collect_avatars: bool,
    known: Profiles,
    insertion_order: VecDeque<PeerKey>,
}

pub(super) struct BatchProfiles<'a> {
    previous: &'a Profiles,
    pub(super) observed: Profiles,
}

impl SenderProfiles {
    pub(super) fn avatar(&self, id: i64, kind: AuthorKind) -> Option<Arc<i64>> {
        let profile = self.known.get(&(PeerNamespace::User, id))?;
        if profile.kind != kind || !matches!(kind, AuthorKind::User | AuthorKind::Bot) {
            return None;
        }
        profile.photo.id.clone()
    }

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
            let key = (PeerNamespace::User, user.id());
            match user {
                tl::enums::User::User(user) => {
                    let previous = batch.get(&key);
                    let mut profile = Profile::user(user, previous);
                    if self.collect_avatars {
                        profile.photo = previous
                            .map(|p| &p.photo)
                            .unwrap_or(&PhotoState::default())
                            .update(user);
                    }
                    batch.observed.insert(key, profile);
                }
                tl::enums::User::Empty(_) => {
                    if let Some(mut profile) =
                        batch.get(&key).filter(|p| p.photo.id.is_some()).cloned()
                    {
                        profile.photo.id = None;
                        batch.observed.insert(key, profile);
                    }
                }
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
            photo: previous.map(|p| p.photo.clone()).unwrap_or_default(),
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
            photo: PhotoState::default(),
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
                photo: PhotoState::default(),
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
    fn avatar_updates_are_independent_of_names_and_do_not_revive_removed_photos() {
        let mut cache = SenderProfiles {
            collect_avatars: true,
            ..Default::default()
        };
        let mut user = raw_tl_user(5, Some("Full"), None, None);
        let photo = |id, personal| {
            Some(
                tl::types::UserProfilePhoto {
                    has_video: false,
                    personal,
                    photo_id: id,
                    stripped_thumb: None,
                    dc_id: 2,
                }
                .into(),
            )
        };
        let observe = |cache: &mut SenderProfiles, user: &tl::types::User| {
            let observed = cache.batch(&[user.clone().into()], &[]).observed;
            cache.remember(observed);
            cache.avatar(5, AuthorKind::User)
        };
        user.photo = photo(101, false);
        let first = observe(&mut cache, &user).expect("full user thumbnail");
        assert_eq!(*first, 101);
        assert!(cache.avatar(5, AuthorKind::Bot).is_none());
        user.min = true;
        user.photo = None;
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &observe(&mut cache, &user).unwrap()
        ));
        user.apply_min_photo = true;
        assert!(observe(&mut cache, &user).is_none());
        user.photo = photo(101, false);
        assert!(!std::sync::Arc::ptr_eq(
            &first,
            &observe(&mut cache, &user).unwrap()
        ));
        user.photo = photo(102, true);
        assert!(observe(&mut cache, &user).is_none());
        user.min = false;
        user.photo = photo(103, false);
        assert_eq!(observe(&mut cache, &user).as_deref(), Some(&103));
        user.photo = Some(tl::enums::UserProfilePhoto::Empty);
        assert!(observe(&mut cache, &user).is_none());
        user.photo = photo(104, false);
        user.deleted = true;
        assert!(observe(&mut cache, &user).is_none());
    }

    #[test]
    fn avatar_minimal_profile_stays_minimal_after_a_rename() {
        let mut cache = SenderProfiles {
            collect_avatars: true,
            ..Default::default()
        };
        let mut user = raw_tl_user(5, Some("First"), None, None);
        user.min = true;
        user.photo = Some(
            tl::types::UserProfilePhoto {
                has_video: false,
                personal: false,
                photo_id: 42,
                stripped_thumb: None,
                dc_id: 2,
            }
            .into(),
        );
        let mut batch = cache.batch(&[user.clone().into()], &[]);
        batch.rename(&tl::types::UpdateUserName {
            user_id: 5,
            first_name: "Second".into(),
            last_name: String::new(),
            usernames: vec![],
        });
        let observed = batch.observed;
        cache.remember(observed);
        assert_eq!(cache.avatar(5, AuthorKind::User).as_deref(), Some(&42));
        user.photo = None;
        let observed = cache.batch(&[user.into()], &[]).observed;
        cache.remember(observed);
        assert!(cache.avatar(5, AuthorKind::User).is_none());
    }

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
