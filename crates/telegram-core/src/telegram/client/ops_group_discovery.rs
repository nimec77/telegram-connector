//! Narrow variant of the joined-group list for cold retained sessions.
//! The SDK iterator stores unrelated peers and update positions. Read raw pages
//! instead, keeping only the requested group references and the next offset.

use super::ops_groups::joined_group;
use super::ops_memberships::{classify, matching_group, supergroup_id};
use super::{MembershipEvidence as Evidence, TelegramClient};
use crate::error::Error;
use crate::telegram::timeout::with_timeout;
use grammers_client::tl::enums::messages::Dialogs;
use grammers_client::tl::enums::{Chat, Dialog, InputPeer, Message, Peer, User};
use grammers_client::tl::functions::messages::GetDialogs;
use grammers_client::{InvocationError, tl};
use grammers_session::types::{PeerAuth, PeerId, PeerRef};

const PAGES_PER_FOLDER: usize = 3;

struct Target {
    id: PeerId,
    candidate: Option<Result<(PeerRef, bool), Evidence>>,
}

impl TelegramClient {
    /// Upper bound on list RPCs across the main folder and archive.
    pub const MAX_DISCOVERY_PAGES: usize = 2 * PAGES_PER_FOLDER;

    /// Resolve up to 20 distinct pinned supergroups in this account's main and
    /// archived dialogs. Call only with permission for dialog discovery. The
    /// caller supplies the overall deadline and admits each page and recheck.
    /// At most six pages of 100 dialogs and one recheck per target are requested.
    /// Results follow input order. A missing dialog never establishes absence.
    ///
    /// # Errors
    /// Invalid input, admission and session failures invalidate the whole batch.
    /// A local upstream failure or timeout affects only the corresponding rows.
    pub async fn discover_group_memberships<F: Future<Output = Result<(), Error>>>(
        &self,
        ids: &[i64],
        mut admit: impl FnMut() -> F,
    ) -> Result<Vec<Result<Evidence, Error>>, Error> {
        if !(1..=20).contains(&ids.len())
            || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        {
            return Err(Error::InvalidInput(
                "Invalid group discovery selection".into(),
            ));
        }
        let mut targets = Vec::with_capacity(ids.len());
        for id in ids {
            targets.push(Target {
                id: supergroup_id(*id, None)?,
                candidate: None,
            });
        }
        let missing = self.find_groups(&mut targets, &mut admit).await?;
        let mut results = Vec::with_capacity(ids.len());
        for target in targets {
            let result = match target.candidate {
                None => missing.clone(),
                Some(Err(reason)) => Ok(reason),
                Some(Ok((reference, joined))) => {
                    admit().await?;
                    local(self.recheck_group(reference, joined).await)?
                }
            };
            results.push(result);
        }
        Ok(results)
    }

    async fn find_groups<F: Future<Output = Result<(), Error>>>(
        &self,
        targets: &mut [Target],
        admit: &mut impl FnMut() -> F,
    ) -> Result<Result<Evidence, Error>, Error> {
        for folder in [0, 1] {
            let mut request = GetDialogs {
                exclude_pinned: false,
                folder_id: Some(folder),
                offset_date: 0,
                offset_id: 0,
                offset_peer: InputPeer::Empty,
                limit: 100,
                hash: 0,
            };
            for _ in 0..PAGES_PER_FOLDER {
                admit().await?;
                let page = with_timeout("membership_dialogs", self.timeouts.resolve_secs, async {
                    Ok(self.group_page(&request).await)
                })
                .await;
                let reply = match page {
                    Ok(Ok(reply)) => reply,
                    Ok(Err(error)) => return local(classify(error, false)),
                    Err(error) => return local(Err(error)),
                };
                let (dialogs, chats, more) = match &reply {
                    Dialogs::Dialogs(r) => (&r.dialogs, &r.chats, None),
                    Dialogs::Slice(r) => (&r.dialogs, &r.chats, Some(r)),
                    Dialogs::NotModified(_) => break,
                };
                collect(targets, dialogs, chats);
                if targets.iter().all(|t| t.candidate.is_some()) {
                    return Ok(Ok(Evidence::UnresolvedPeer));
                }
                let Some(next) = more.and_then(|page| next_page(&request, page)) else {
                    break;
                };
                request = next;
            }
        }
        Ok(Ok(Evidence::UnresolvedPeer))
    }

    async fn group_page(&self, request: &GetDialogs) -> Result<Dialogs, InvocationError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = &self.metadata_fixture {
            return Ok(fixture.group_dialogs(request.folder_id.unwrap_or(0)));
        }
        self.read_once(request).await
    }

    async fn recheck_group(&self, reference: PeerRef, joined: bool) -> Result<Evidence, Error> {
        use tl::enums::messages::Chats;
        let reply = with_timeout(
            "check_group_membership",
            self.timeouts.resolve_secs,
            async { Ok(self.read_group(reference).await) },
        )
        .await?;
        let chats = match reply {
            Ok(Chats::Chats(r)) => r.chats,
            Ok(Chats::Slice(r)) if r.count == 1 => r.chats,
            Ok(Chats::Slice(_)) => return Ok(Evidence::Inconclusive),
            Err(error) => return classify(error, false),
        };
        let row = match matching_group(&chats, reference.id, None) {
            Ok(row) => row,
            Err(reason) => return Ok(reason),
        };
        if row.access_hash != Some(reference.auth.hash()) || row.left == joined {
            return Ok(Evidence::Inconclusive);
        }
        Ok(if joined {
            Evidence::Member
        } else {
            Evidence::NotMember
        })
    }
}

fn local(result: Result<Evidence, Error>) -> Result<Result<Evidence, Error>, Error> {
    match result {
        Err(e) if !matches!(e, Error::Timeout { .. } | Error::TelegramApi(_)) => Err(e),
        row => Ok(row),
    }
}

fn collect(targets: &mut [Target], dialogs: &[Dialog], chats: &[Chat]) {
    for dialog in dialogs {
        let Dialog::Dialog(d) = dialog else { continue };
        let Peer::Channel(channel) = &d.peer else {
            continue;
        };
        let Some(target) = targets
            .iter_mut()
            .find(|t| t.id.bare_id() == Some(channel.channel_id))
        else {
            continue;
        };
        target.candidate = Some(if target.candidate.is_some() {
            Err(Evidence::Inconclusive)
        } else {
            candidate(chats, target.id)
        });
    }
}

fn candidate(chats: &[Chat], id: PeerId) -> Result<(PeerRef, bool), Evidence> {
    let mut matching = chats.iter().filter(|chat| match chat {
        Chat::Channel(c) => Some(c.id) == id.bare_id(),
        Chat::ChannelForbidden(c) => Some(c.id) == id.bare_id(),
        _ => false,
    });
    let row = matching.next().ok_or(Evidence::Inconclusive)?;
    if matching.next().is_some() {
        return Err(Evidence::Inconclusive);
    }
    let group = matching_group(std::slice::from_ref(row), id, None)?;
    let hash = group
        .access_hash
        .filter(|h| *h != 0)
        .ok_or(Evidence::UnresolvedPeer)?;
    Ok((
        PeerRef {
            id,
            auth: PeerAuth::from_hash(hash),
        },
        joined_group(row),
    ))
}

// Only the cursor's peer, top ID and date are needed. Never read message
// bodies, use a message as membership evidence, or keep a page across awaits.
fn next_page(
    previous: &GetDialogs,
    page: &tl::types::messages::DialogsSlice,
) -> Option<GetDialogs> {
    let last = page.dialogs.iter().rev().find_map(|dialog| match dialog {
        Dialog::Dialog(d) if !d.pinned && d.top_message > 0 => Some(d),
        _ => None,
    });
    let Some(last) = last else {
        return (!previous.exclude_pinned && page.dialogs.iter().any(Dialog::pinned)).then(|| {
            GetDialogs {
                exclude_pinned: true,
                ..previous.clone()
            }
        });
    };
    let date = page.messages.iter().find_map(|msg| {
        let (peer, id, date) = match msg {
            Message::Message(m) => (&m.peer_id, m.id, m.date),
            Message::Service(m) => (&m.peer_id, m.id, m.date),
            Message::Empty(_) => return None,
        };
        (*peer == last.peer && id == last.top_message && date > 0).then_some(date)
    })?;
    let offset = cursor_peer(&last.peer, page)?;
    let next = GetDialogs {
        exclude_pinned: true,
        offset_id: last.top_message,
        offset_date: date,
        offset_peer: offset,
        ..previous.clone()
    };
    (next != *previous).then_some(next)
}

fn cursor_peer(peer: &Peer, page: &tl::types::messages::DialogsSlice) -> Option<InputPeer> {
    match peer {
        Peer::Chat(p) => Some(tl::types::InputPeerChat { chat_id: p.chat_id }.into()),
        Peer::Channel(p) => page.chats.iter().find_map(|row| match row {
            Chat::Channel(c) if c.id == p.channel_id && !c.min => Some(
                tl::types::InputPeerChannel {
                    channel_id: c.id,
                    access_hash: c.access_hash.filter(|h| *h != 0)?,
                }
                .into(),
            ),
            _ => None,
        }),
        Peer::User(p) => page.users.iter().find_map(|row| match row {
            User::User(u) if u.id == p.user_id && u.is_self => Some(InputPeer::PeerSelf),
            User::User(u) if u.id == p.user_id && !u.min => Some(
                tl::types::InputPeerUser {
                    user_id: u.id,
                    access_hash: u.access_hash.filter(|h| *h != 0)?,
                }
                .into(),
            ),
            _ => None,
        }),
    }
}

#[cfg(test)]
#[path = "tests/ops_group_discovery.rs"]
mod tests;
