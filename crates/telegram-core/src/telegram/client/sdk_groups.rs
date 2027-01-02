//! Single SDK dialog traversal for the ordinary directory and retained-account checks.
//! The SDK constructs every page request. Its temporary client has no transport
//! of its own. Pages go through this account's already-running sender exactly once.

use super::TelegramClient;
use super::ops_memberships::classify;
use crate::error::Error;
use crate::telegram::timeout::with_timeout;
use grammers_client::client::ClientConfiguration;
use grammers_client::peer::Dialog as SdkDialog;
use grammers_client::tl::enums::messages::Dialogs;
use grammers_client::tl::enums::{Chat, Dialog, InputChannel, Message, Peer, User};
use grammers_client::tl::functions::messages::GetDialogs;
use grammers_client::{Client, InvocationError};
use grammers_mtsender::{SenderPoolFatHandle, SenderPoolHandle};
use grammers_session::storages::{MemorySession, erase};
use grammers_session::types::PeerId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Non-identifying evidence of the SDK walk, suitable for a bounded diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ListCoverage {
    /// The SDK asked for another page.
    pub paginated: bool,
    /// Only a verified end permits absence to be reported.
    pub complete: bool,
    /// Coarse stop category. No identifiers or raw Telegram errors.
    pub stop: ListStop,
}

/// Terminal result of an SDK list traversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListStop {
    /// The SDK exhausted a consistent list.
    Exhausted,
    /// The reported total and observed dialogs disagree.
    CountMismatch,
    /// A folder summary was not independently covered by archived dialogs.
    ArchivePreview,
    /// The SDK listed a community whose linked chats may be hidden.
    CollapsedCommunity,
    /// A response could not safely be linked to its peers.
    InvalidPage,
    /// An incomplete offset prevents proving full coverage.
    UnsafeOffset,
    /// The same position or peer was repeated.
    Repeated,
    /// Telegram did not provide a requested page.
    Upstream,
    /// The list or a page hit its time limit.
    Timeout,
}

// Only SDK entries can establish membership. Ancillary metadata can veto
// an unsafe negative or identify a conflicting peer but cannot add a member.
pub(super) enum GroupEntry<'a> {
    Listed(&'a SdkDialog),
    Indirect(PeerId),
    Ambiguous(PeerId),
}

#[derive(Default)]
struct Walk {
    seen: HashSet<PeerId>,
    expected: Option<usize>,
    archive_preview: Option<PeerId>,
    archived: HashSet<PeerId>,
    collapsed: bool,
    pins: usize,
    pages: usize,
    issue: Option<ListStop>,
}

impl Walk {
    fn coverage(&self, forced: Option<ListStop>) -> ListCoverage {
        let mismatch = self.expected.is_some_and(|n| n != self.seen.len());
        let unresolved_archive = self
            .archive_preview
            .is_some_and(|id| !self.archived.contains(&id));
        // A summary can be counted as a dialog by the SDK, but is never
        // evidence for the group whose peer it references.
        let preview_count =
            self.archive_preview.is_some() && self.expected == Some(self.seen.len() + 1);
        let stop = forced
            .or(self.issue)
            .unwrap_or(if unresolved_archive || preview_count {
                ListStop::ArchivePreview
            } else if mismatch {
                ListStop::CountMismatch
            } else if self.collapsed {
                ListStop::CollapsedCommunity
            } else {
                ListStop::Exhausted
            });
        ListCoverage {
            paginated: self.pages > 1,
            complete: stop == ListStop::Exhausted,
            stop,
        }
    }

    // The pinned SDK assumes complete peer maps and authority on every
    // last-message reference. Validate those assumptions before SDK conversion.
    // Never generate an offset or supply an invented peer/access hash.
    fn inspect(
        &mut self,
        page: &mut Dialogs,
        limit: usize,
        visit: &mut impl FnMut(GroupEntry<'_>),
    ) -> Result<(), ListStop> {
        let (dialogs, users, chats, messages, slice) = match page {
            Dialogs::Dialogs(p) => (
                &mut p.dialogs,
                &mut p.users,
                &mut p.chats,
                &mut p.messages,
                None,
            ),
            Dialogs::Slice(p) => (
                &mut p.dialogs,
                &mut p.users,
                &mut p.chats,
                &mut p.messages,
                Some(p.count),
            ),
            Dialogs::NotModified(_) => return Err(ListStop::InvalidPage),
        };
        if let Some(n) = slice {
            let n = usize::try_from(n).map_err(|_| ListStop::InvalidPage)?;
            if n == 0 || dialogs.is_empty() {
                return Err(ListStop::InvalidPage);
            }
            let total = *self.expected.get_or_insert(n);
            if total != n && total != n + self.pins {
                self.issue = Some(ListStop::CountMismatch);
            }
        }
        let mut peers = HashMap::new();
        let mut ambiguous = HashSet::new();
        let mut add = |id: Option<PeerId>, auth: bool| -> Result<(), ListStop> {
            let id = id.ok_or(ListStop::InvalidPage)?;
            if peers.insert(id, auth).is_some() {
                ambiguous.insert(id);
            }
            Ok(())
        };
        for u in users.iter() {
            add(
                PeerId::user(u.id()),
                matches!(u, User::User(u) if !u.min && u.access_hash.is_some()),
            )?;
        }
        for c in chats.iter() {
            let hint = match c {
                Chat::Channel(c) => Some(c.id),
                Chat::ChannelForbidden(c) => Some(c.id),
                Chat::Chat(c) => match &c.migrated_to {
                    Some(InputChannel::Channel(m)) => Some(m.channel_id),
                    Some(InputChannel::FromMessage(m)) => Some(m.channel_id),
                    _ => None,
                },
                _ => None,
            };
            if let Some(id) = hint.and_then(PeerId::channel) {
                visit(GroupEntry::Indirect(id));
            }
            match c {
                Chat::Channel(c) => add(PeerId::channel(c.id), !c.min && c.access_hash.is_some())?,
                Chat::ChannelForbidden(c) => add(PeerId::channel(c.id), true)?,
                Chat::Community(c) => {
                    add(PeerId::channel(c.id), !c.min && c.access_hash.is_some())?
                }
                Chat::CommunityForbidden(c) => add(PeerId::channel(c.id), c.access_hash.is_some())?,
                c => add(PeerId::chat(c.id()), true)?,
            }
        }
        let before = dialogs.len();
        dialogs.retain(|d| {
            let Some(id) = dialog_id(d) else {
                return false;
            };
            if !peers.contains_key(&id) || ambiguous.contains(&id) {
                visit(GroupEntry::Ambiguous(id));
                return false;
            }
            true
        });
        if dialogs.len() != before {
            self.issue = Some(ListStop::InvalidPage);
        }
        messages.retain(|m| {
            let id = match m {
                Message::Message(m) => typed_id(&m.peer_id),
                Message::Service(m) => typed_id(&m.peer_id),
                Message::Empty(_) => None,
            };
            id.is_some_and(|p| peers.get(&p) == Some(&true))
        });
        if slice.is_some() && dialogs.len() >= limit {
            let last = dialogs.last().ok_or(ListStop::InvalidPage)?;
            let can_reference = dialog_id(last).is_some_and(|id| peers.get(&id) == Some(&true));
            let top = match last {
                Dialog::Dialog(row) => Some(row.top_message),
                Dialog::Folder(summary) => Some(summary.top_message),
                Dialog::Community(_) => None,
            };
            let peer = dialog_id(last);
            let mut tail = messages.iter().filter_map(|msg| match msg {
                Message::Message(m) if typed_id(&m.peer_id) == peer => Some((m.id, m.date)),
                Message::Service(m) if typed_id(&m.peer_id) == peer => Some((m.id, m.date)),
                _ => None,
            });
            // The SDK associates each top message with its first dialog.
            // A preceding folder preview can consume the tail's message.
            let usable = dialogs.iter().filter(|d| dialog_id(d) == peer).count() == 1
                && tail
                    .next()
                    .is_some_and(|(id, date)| Some(id) == top && id > 0 && date > 0)
                && tail.next().is_none();
            if !usable {
                // Keep the SDK's own continuation, but never prove absence
                // when its timestamp may be from a different peer.
                self.issue = Some(ListStop::UnsafeOffset);
            }
            if !can_reference || messages.is_empty() {
                // DialogIter unwraps the final peer authority before yielding
                // any buffered rows. Let it drain this page without computing
                // an unsafe continuation. The result is explicitly partial.
                self.issue = Some(ListStop::UnsafeOffset);
                *page = Dialogs::Dialogs(grammers_client::tl::types::messages::Dialogs {
                    dialogs: std::mem::take(dialogs),
                    messages: std::mem::take(messages),
                    chats: std::mem::take(chats),
                    users: std::mem::take(users),
                });
            }
        }
        Ok(())
    }
}

fn dialog_id(d: &Dialog) -> Option<PeerId> {
    match d {
        Dialog::Dialog(d) => typed_id(&d.peer),
        Dialog::Folder(d) => typed_id(&d.peer),
        Dialog::Community(d) => PeerId::channel(d.community_id),
    }
}

fn typed_id(p: &Peer) -> Option<PeerId> {
    match p {
        Peer::Channel(c) => PeerId::channel(c.channel_id),
        Peer::Chat(c) => PeerId::chat(c.chat_id),
        Peer::User(c) => PeerId::user(c.user_id),
    }
}

impl TelegramClient {
    pub(super) async fn walk_group_list<F: Future<Output = Result<(), Error>>>(
        &self,
        mut admit: impl FnMut() -> F,
        mut visit: impl FnMut(GroupEntry<'_>),
    ) -> Result<ListCoverage, Error> {
        let (thin, mut pages) = SenderPoolHandle::dialog_requests();
        let sdk = Client::with_configuration(
            SenderPoolFatHandle {
                thin,
                session: erase(Arc::new(MemorySession::default())),
                api_id: self.api_id,
            },
            ClientConfiguration {
                auto_cache_peers: false,
            },
        );
        let mut iter = sdk.iter_dialogs();
        let mut walk = Walk::default();
        let mut last_request = None;
        let mut previous_size = None;
        let run = with_timeout("joined_groups", self.timeouts.history_secs, async {
            loop {
                let next = iter.next();
                tokio::pin!(next);
                let dialog = loop {
                    let call = tokio::select! {
                        biased;
                        item = &mut next => break item,
                        call = pages.next_page() => call,
                    };
                    let Ok(call) = call else {
                        return Ok(Some(ListStop::Upstream));
                    };
                    if last_request.as_ref() == Some(&call.request)
                        || previous_size == Some(walk.seen.len())
                    {
                        return Ok(Some(ListStop::Repeated));
                    }
                    previous_size = Some(walk.seen.len());
                    tokio::task::yield_now().await;
                    admit().await?;
                    walk.pages += 1;
                    let mut page = match self.sdk_dialog_page(&call.request).await? {
                        Ok(page) => page,
                        Err(error) => {
                            return match classify(error, false) {
                                Err(e @ (Error::RateLimit { .. } | Error::Auth(_))) => Err(e),
                                _ => Ok(Some(ListStop::Upstream)),
                            };
                        }
                    };
                    if let Err(stop) =
                        walk.inspect(&mut page, call.request.limit as usize, &mut visit)
                    {
                        return Ok(Some(stop));
                    }
                    last_request = Some(call.request.clone());
                    call.respond(page)
                        .map_err(|_| Error::TelegramApi("Dialog iterator unavailable".into()))?;
                };
                let d = match dialog {
                    Ok(Some(d)) => d,
                    Ok(None) => return Ok(None),
                    Err(_) => return Ok(Some(ListStop::Upstream)),
                };
                if d.raw.pinned() {
                    walk.pins += 1;
                }
                match &d.raw {
                    Dialog::Folder(summary) => {
                        let grammers_client::tl::enums::Folder::Folder(folder) = &summary.folder;
                        if folder.id != 1 || walk.archive_preview.replace(d.peer_id()).is_some() {
                            walk.issue = Some(ListStop::InvalidPage);
                        }
                        continue;
                    }
                    Dialog::Community(_) => {
                        // A community occupies a typed SDK slot. It is not
                        // a supergroup or proof that its children are absent.
                        if let grammers_client::peer::Peer::Community(c) = d.peer() {
                            walk.collapsed |= c.raw.collapsed_in_dialogs || c.raw.min;
                        } else {
                            walk.issue = Some(ListStop::InvalidPage);
                            visit(GroupEntry::Ambiguous(d.peer_id()));
                            continue;
                        }
                    }
                    Dialog::Dialog(row) => match row.folder_id {
                        Some(1) => {
                            walk.archived.insert(d.peer_id());
                        }
                        Some(0) | None => (),
                        _ => walk.issue = Some(ListStop::InvalidPage),
                    },
                }
                if !walk.seen.insert(d.peer_id()) {
                    walk.issue = Some(ListStop::Repeated);
                }
                visit(GroupEntry::Listed(&d));
            }
        })
        .await;
        match run {
            Ok(reason) => Ok(walk.coverage(reason)),
            Err(Error::Timeout { .. }) => Ok(walk.coverage(Some(ListStop::Timeout))),
            Err(e) => Err(e),
        }
    }

    async fn sdk_dialog_page(
        &self,
        request: &GetDialogs,
    ) -> Result<Result<Dialogs, InvocationError>, Error> {
        with_timeout("joined_group_page", self.timeouts.resolve_secs, async {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(fixture) = &self.metadata_fixture {
                fixture.wait_for_group_probe().await;
                return Ok(Ok(fixture.sdk_page(request)));
            }
            Ok(self.read_once(request).await)
        })
        .await
    }
}
