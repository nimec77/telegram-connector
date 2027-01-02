//! A non-persisting source for the owner's joined-group list. The normal SDK
//! iterator writes unrelated peers and channel update positions to the session.
//! Use the same group-list selection with raw dialog pages and no peer map.

use super::{
    Dialog, Dialogs, Evidence, Folder, GetDialogs, Peer, TelegramClient, classify, next_page,
    rejected_cursor, supergroup_id, unique,
};
use crate::error::Error;
use crate::telegram::timeout::with_timeout;
use grammers_client::tl::enums::{Chat, InputChannel};
use grammers_session::types::PeerId;
use std::collections::HashSet;

// These typed keys exist only while walking this request's two folders.
#[derive(Default)]
struct Coverage {
    visited: HashSet<PeerId>,
    archive_preview: Option<PeerId>,
}

fn typed_id(peer: &Peer) -> Option<PeerId> {
    match peer {
        Peer::User(u) => PeerId::user(u.user_id),
        Peer::Chat(c) => PeerId::chat(c.chat_id),
        Peer::Channel(c) => PeerId::channel(c.channel_id),
    }
}

struct Selection {
    id: PeerId,
    observed: Option<Evidence>,
    indirect: bool,
}

impl TelegramClient {
    /// Read the retained owner's joined groups without populating a peer cache.
    /// Both regular and archived dialogs are paged under a single traversal
    /// timeout. The caller must verify fresh list consent and admit each page.
    /// Only the supplied typed supergroup pins are returned, in input order.
    ///
    /// # Errors
    /// Invalid pins, authorization, flood or admission failure abort the check.
    /// A partial list can establish matches but never absence.
    pub async fn joined_group_memberships<F: Future<Output = Result<(), Error>>>(
        &self,
        ids: &[i64],
        mut admit: impl FnMut() -> F,
    ) -> Result<Vec<Evidence>, Error> {
        if !(1..=20).contains(&ids.len())
            || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        {
            return Err(Error::InvalidInput("Invalid joined group selection".into()));
        }
        let mut targets = ids
            .iter()
            .map(|&id| {
                Ok(Selection {
                    id: supergroup_id(id, None)?,
                    observed: None,
                    indirect: false,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let scan = with_timeout("joined_groups", self.timeouts.history_secs, async {
            let mut complete = true;
            let mut coverage = Coverage::default();
            for folder in [0, 1] {
                complete &= self
                    .list_folder(folder, &mut targets, &mut coverage, &mut admit)
                    .await?;
            }
            Ok(complete && coverage.archive_preview.is_none())
        })
        .await;
        let complete = match scan {
            Ok(complete) => complete,
            Err(Error::Timeout { .. } | Error::TelegramApi(_)) => false,
            Err(error) => return Err(error),
        };
        Ok(targets
            .into_iter()
            .map(|t| match t.observed {
                Some(Evidence::Member) => Evidence::Member,
                Some(Evidence::NotMember) if complete => Evidence::NotMember,
                None if complete && !t.indirect => Evidence::NotMember,
                _ => Evidence::Inconclusive,
            })
            .collect())
    }

    async fn list_folder<F: Future<Output = Result<(), Error>>>(
        &self,
        id: i32,
        targets: &mut [Selection],
        coverage: &mut Coverage,
        admit: &mut impl FnMut() -> F,
    ) -> Result<bool, Error> {
        let mut folder = Folder::new(id);
        let visited = &mut coverage.visited;
        let initial = visited.len();
        let mut expected = None;
        let mut reliable = true;
        let mut pinned = 0;
        while let Some(request) = folder.next.take() {
            // Keep the enclosing timeout/cancellation responsive even when
            // pages and admission are immediately ready.
            tokio::task::yield_now().await;
            admit().await?;
            let Some(page) = self.list_page(&request).await? else {
                return Ok(false);
            };
            let (dialogs, chats, slice) = match &page {
                Dialogs::Dialogs(p) => (&p.dialogs, &p.chats, None),
                Dialogs::Slice(p) => (&p.dialogs, &p.chats, Some(p)),
                Dialogs::NotModified(_) => return Ok(false),
            };
            let before = visited.len();
            for target in targets.iter_mut() {
                // A migration, archive preview or incidental chat is not a
                // listed group. Its absence from the ordinary dialogs cannot
                // prove a negative for that pin.
                target.indirect |= chats.iter().any(|chat| match chat {
                    Chat::Channel(c) => Some(c.id) == target.id.bare_id(),
                    Chat::ChannelForbidden(c) => Some(c.id) == target.id.bare_id(),
                    Chat::Chat(c) => match &c.migrated_to {
                        Some(InputChannel::Channel(peer)) => {
                            Some(peer.channel_id) == target.id.bare_id()
                        }
                        Some(InputChannel::FromMessage(peer)) => {
                            Some(peer.channel_id) == target.id.bare_id()
                        }
                        _ => false,
                    },
                    _ => false,
                });
            }
            for dialog in dialogs {
                let Dialog::Dialog(row) = dialog else {
                    // A preview does not count as a dialog. Its typed peer
                    // must appear in the actual archive before claiming absence.
                    if let Dialog::Folder(summary) = dialog
                        && id == 0
                        && coverage.archive_preview.is_none()
                        && let Some(peer) = typed_id(&summary.peer)
                    {
                        coverage.archive_preview = Some(peer);
                    } else {
                        reliable = false;
                    }
                    continue;
                };
                let peer = typed_id(&row.peer);
                let Some(peer) = peer else {
                    reliable = false;
                    continue;
                };
                if row.folder_id.is_some_and(|folder| folder != id) {
                    reliable = false;
                }
                if id == 1 && coverage.archive_preview == Some(peer) {
                    coverage.archive_preview = None;
                }
                if !visited.insert(peer) {
                    reliable = false;
                } else if row.pinned {
                    pinned += 1;
                }
                if let Some(t) = targets.iter_mut().find(|t| t.id == peer) {
                    let evidence = self.listed_supergroup(peer, chats);
                    t.observed = Some(match t.observed {
                        Some(prior) if prior != evidence => Evidence::Inconclusive,
                        _ => evidence,
                    });
                }
            }
            let distinct = visited.len() - initial;
            let Some(slice) = slice else {
                return Ok(reliable && expected.is_none_or(|n| n == distinct));
            };
            let Ok(count) = usize::try_from(slice.count) else {
                return Ok(false);
            };
            // An empty slice supplies no coverage evidence. Only the full
            // Dialogs constructor can certify a genuinely empty folder.
            if count == 0 || dialogs.is_empty() {
                return Ok(false);
            }
            // Some continuations omit pinned entries from the declared total.
            // Never infer absence from a short page, an unstable total, or a
            // non-advancing offset.
            let total = *expected.get_or_insert(count);
            if count != total && !(request.exclude_pinned && count + pinned == total) {
                reliable = false;
            }
            if distinct > total {
                reliable = false;
            }
            if reliable && distinct == total {
                return Ok(true);
            }
            if visited.len() == before && !dialogs.iter().any(Dialog::pinned) {
                return Ok(false);
            }
            let Ok(next) = next_page(&request, slice, &mut folder.seen) else {
                return Ok(false);
            };
            folder.next = Some(next);
        }
        Ok(false)
    }

    async fn list_page(&self, request: &GetDialogs) -> Result<Option<Dialogs>, Error> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = &self.metadata_fixture {
            fixture.wait_for_group_probe().await;
            let script = fixture
                .joined_list
                .as_ref()
                .expect("unexpected full joined list read");
            let (folder, page) = script
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected dialog page");
            assert_eq!(request.folder_id, Some(folder));
            return Ok(Some(page));
        }
        let reply = with_timeout("joined_group_page", self.timeouts.resolve_secs, async {
            Ok(self.read_once(request).await)
        })
        .await?;
        match reply {
            Ok(page) => Ok(Some(page)),
            Err(error) if rejected_cursor(request, &error) => Ok(None),
            Err(error) => {
                classify(error, false)?;
                Err(Error::TelegramApi("Joined group list unavailable".into()))
            }
        }
    }

    fn listed_supergroup(&self, peer: PeerId, chats: &[Chat]) -> Evidence {
        let row = unique(chats.iter().filter(|chat| match chat {
            Chat::Channel(c) => Some(c.id) == peer.bare_id(),
            Chat::ChannelForbidden(c) => Some(c.id) == peer.bare_id(),
            _ => false,
        }));
        let Some(chat @ Chat::Channel(group)) = row else {
            return Evidence::Inconclusive;
        };
        if group.min || group.broadcast || !group.megagroup || group.monoforum {
            return Evidence::Inconclusive;
        }
        if self.in_joined_group_list(chat) {
            Evidence::Member
        } else if group.left {
            Evidence::NotMember
        } else {
            Evidence::Inconclusive
        }
    }
}
