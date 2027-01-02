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

mod joined_list;

const FIRST_PASS_PAGES: usize = 3;

/// Why a folder stopped contributing to a bounded membership check.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderStop {
    /// No request was necessary for this folder.
    NotStarted,
    /// Every target has evidence or a specific rejection.
    TargetsFound,
    /// Telegram returned a final page.
    Terminal,
    /// A continuation was available at the shared page limit.
    PageBudget,
    /// No complete cursor was available.
    CursorMissing,
    /// A page would reuse a previous cursor.
    NoProgress,
    /// Telegram returned no page for the uncached request.
    NotModified,
    /// Telegram rejected this folder's continuation.
    CursorRejected,
    /// An upstream fault prevented further discovery.
    Failed,
}

/// Last discovery stage for one input row. Contains no peer or account data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryStage {
    /// No matching channel dialog was observed.
    NotSeen,
    /// A full group lacked usable authority in this session.
    MissingHash,
    /// A dialog did not identify a usable full supergroup.
    RejectedPeer,
    /// Duplicate or contradictory evidence prevented a decision.
    Conflict,
    /// A fresh membership request was made.
    Recheck,
}

/// Request-local diagnostics in input order. Never carries raw cursor data.
pub struct DiscoveryTrace {
    /// Regular chat list outcome.
    pub main: FolderStop,
    /// Archive outcome.
    pub archive: FolderStop,
    /// One coarse stage per requested target.
    pub rows: Vec<DiscoveryStage>,
}

struct Folder {
    next: Option<GetDialogs>,
    // Only request-local pagination coordinates, never peer access hashes.
    seen: Vec<(Peer, i32)>,
    stop: FolderStop,
}

impl Folder {
    fn new(id: i32) -> Self {
        Self {
            next: Some(GetDialogs {
                exclude_pinned: false,
                folder_id: Some(id),
                offset_date: 0,
                offset_id: 0,
                offset_peer: InputPeer::Empty,
                limit: 100,
                hash: 0,
            }),
            seen: Vec::new(),
            stop: FolderStop::NotStarted,
        }
    }
}

struct Target {
    id: PeerId,
    candidate: Option<Result<(PeerRef, bool), Evidence>>,
    stage: DiscoveryStage,
}

impl TelegramClient {
    /// Upper bound on list RPCs across the main folder and archive.
    pub const MAX_DISCOVERY_PAGES: usize = 2 * FIRST_PASS_PAGES;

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
        admit: impl FnMut() -> F,
    ) -> Result<Vec<Result<Evidence, Error>>, Error> {
        self.discover_group_memberships_traced(ids, admit)
            .await
            .map(|(rows, _)| rows)
    }

    /// As [`Self::discover_group_memberships`], returning coarse per-request
    /// evidence for the authenticated caller to use after revalidation.
    ///
    /// # Errors
    /// Shared validation, authorization and admission failures return no trace.
    pub async fn discover_group_memberships_traced<F: Future<Output = Result<(), Error>>>(
        &self,
        ids: &[i64],
        mut admit: impl FnMut() -> F,
    ) -> Result<(Vec<Result<Evidence, Error>>, DiscoveryTrace), Error> {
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
                stage: DiscoveryStage::NotSeen,
            });
        }
        let mut folders = [Folder::new(0), Folder::new(1)];
        let missing = self
            .find_groups(&mut targets, &mut folders, &mut admit)
            .await?;
        let halt = if folders
            .iter()
            .any(|folder| folder.stop == FolderStop::Failed)
        {
            FolderStop::Failed
        } else if targets.iter().all(|target| target.candidate.is_some()) {
            FolderStop::TargetsFound
        } else {
            FolderStop::PageBudget
        };
        for folder in &mut folders {
            if folder.next.is_some() && folder.stop != FolderStop::NotStarted {
                folder.stop = halt;
            }
        }
        let trace = DiscoveryTrace {
            main: folders[0].stop,
            archive: folders[1].stop,
            rows: targets.iter().map(|t| t.stage).collect(),
        };
        drop(folders);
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
        Ok((results, trace))
    }

    async fn find_groups<F: Future<Output = Result<(), Error>>>(
        &self,
        targets: &mut [Target],
        folders: &mut [Folder; 2],
        admit: &mut impl FnMut() -> F,
    ) -> Result<Result<Evidence, Error>, Error> {
        let mut remaining = Self::MAX_DISCOVERY_PAGES;
        let mut missing = Ok(Evidence::UnresolvedPeer);
        // Each folder gets three chances before either can borrow unused
        // capacity. An active folder resumes with its own exact cursor.
        for index in [0, 1, 0, 1] {
            let folder = &mut folders[index];
            for _ in 0..FIRST_PASS_PAGES {
                if remaining == 0 {
                    return Ok(missing);
                }
                let Some(request) = folder.next.take() else {
                    break;
                };
                admit().await?;
                remaining -= 1;
                let page = with_timeout("membership_dialogs", self.timeouts.resolve_secs, async {
                    Ok(self.group_page(&request).await)
                })
                .await;
                let reply = match page {
                    Ok(Ok(reply)) => reply,
                    Ok(Err(error)) if rejected_cursor(&request, &error) => {
                        folder.stop = FolderStop::CursorRejected;
                        let reason = local(classify(error, false))?;
                        if missing.is_ok() {
                            missing = reason;
                        }
                        break;
                    }
                    Ok(Err(error)) => {
                        folder.stop = FolderStop::Failed;
                        return local(classify(error, false));
                    }
                    Err(error) => {
                        folder.stop = FolderStop::Failed;
                        return local(Err(error));
                    }
                };
                let (dialogs, chats, more) = match &reply {
                    Dialogs::Dialogs(r) => (&r.dialogs, &r.chats, None),
                    Dialogs::Slice(r) => (&r.dialogs, &r.chats, Some(r)),
                    Dialogs::NotModified(_) => {
                        folder.stop = FolderStop::NotModified;
                        break;
                    }
                };
                collect(targets, dialogs, chats);
                if targets.iter().all(|t| t.candidate.is_some()) {
                    folder.stop = FolderStop::TargetsFound;
                    return Ok(missing);
                }
                let Some(slice) = more else {
                    folder.stop = FolderStop::Terminal;
                    break;
                };
                match next_page(&request, slice, &mut folder.seen) {
                    Ok(next) => {
                        folder.next = Some(next);
                        folder.stop = FolderStop::PageBudget;
                    }
                    Err(stop) => {
                        folder.stop = stop;
                        break;
                    }
                }
            }
        }
        Ok(missing)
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

fn rejected_cursor(request: &GetDialogs, error: &InvocationError) -> bool {
    let InvocationError::Rpc(rpc) = error else {
        return false;
    };
    request.offset_id > 0
        && rpc.code == 400
        && matches!(
            rpc.name.as_str(),
            "OFFSET_PEER_ID_INVALID" | "PEER_ID_INVALID" | "CHANNEL_INVALID" | "CHAT_ID_INVALID"
        )
}

fn collect(targets: &mut [Target], dialogs: &[Dialog], chats: &[Chat]) {
    for target in targets {
        let mut entries = dialogs.iter().filter(|dialog| {
            let Dialog::Dialog(row) = dialog else {
                return false;
            };
            matches!(&row.peer, Peer::Channel(peer) if Some(peer.channel_id) == target.id.bare_id())
        });
        if entries.next().is_none() {
            continue;
        }
        let current = candidate(chats, target.id);
        // Backing up to a usable offset can repeat a trailing dialog on the
        // next page. Only identical full references and membership may overlap.
        if entries.next().is_some()
            || target
                .candidate
                .is_some_and(|prior| prior.is_err() || prior != current)
        {
            target.candidate = Some(Err(Evidence::Inconclusive));
            target.stage = DiscoveryStage::Conflict;
            continue;
        }
        target.stage = match current {
            Err(Evidence::UnresolvedPeer) => DiscoveryStage::MissingHash,
            Err(_) => DiscoveryStage::RejectedPeer,
            Ok(_) => DiscoveryStage::Recheck,
        };
        target.candidate = Some(current);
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
    seen: &mut Vec<(Peer, i32)>,
) -> Result<GetDialogs, FolderStop> {
    for dialog in page.dialogs.iter().rev() {
        let Dialog::Dialog(row) = dialog else {
            continue;
        };
        if row.pinned || row.top_message <= 0 {
            continue;
        }
        let Some(date) = unique(page.messages.iter().filter_map(|msg| {
            let (peer, id, date) = match msg {
                Message::Message(m) => (&m.peer_id, m.id, m.date),
                Message::Service(m) => (&m.peer_id, m.id, m.date),
                Message::Empty(_) => return None,
            };
            (*peer == row.peer && id == row.top_message && date > 0).then_some(date)
        })) else {
            continue;
        };
        let Some(offset_peer) = cursor_peer(&row.peer, page) else {
            continue;
        };
        let key = (row.peer.clone(), row.top_message);
        if seen.contains(&key) {
            return Err(FolderStop::NoProgress);
        }
        seen.push(key);
        return Ok(GetDialogs {
            exclude_pinned: true,
            offset_id: row.top_message,
            offset_date: date,
            offset_peer,
            ..previous.clone()
        });
    }
    if !previous.exclude_pinned
        && !page.dialogs.is_empty()
        && page.dialogs.iter().all(Dialog::pinned)
    {
        return Ok(GetDialogs {
            exclude_pinned: true,
            ..previous.clone()
        });
    }
    Err(FolderStop::CursorMissing)
}

// Telegram offsets refer to one specific record. Never pick between
// duplicate matches when calculating pagination coordinates.
fn unique<T>(mut candidates: impl Iterator<Item = T>) -> Option<T> {
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

fn cursor_peer(peer: &Peer, page: &tl::types::messages::DialogsSlice) -> Option<InputPeer> {
    match peer {
        Peer::Chat(p) => Some(tl::types::InputPeerChat { chat_id: p.chat_id }.into()),
        Peer::Channel(p) => {
            let row = unique(page.chats.iter().filter(|row| match row {
                Chat::Channel(c) => c.id == p.channel_id,
                Chat::ChannelForbidden(c) => c.id == p.channel_id,
                _ => false,
            }))?;
            let Chat::Channel(c) = row else { return None };
            if c.min {
                return None;
            }
            Some(
                tl::types::InputPeerChannel {
                    channel_id: c.id,
                    access_hash: c.access_hash.filter(|h| *h != 0)?,
                }
                .into(),
            )
        }
        Peer::User(p) => {
            let row = unique(page.users.iter().filter(|row| row.id() == p.user_id))?;
            let User::User(u) = row else { return None };
            if u.is_self {
                return Some(InputPeer::PeerSelf);
            }
            if u.min {
                return None;
            }
            Some(
                tl::types::InputPeerUser {
                    user_id: u.id,
                    access_hash: u.access_hash.filter(|h| *h != 0)?,
                }
                .into(),
            )
        }
    }
}

#[cfg(test)]
#[path = "tests/ops_group_discovery.rs"]
mod tests;
