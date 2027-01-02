//! Provider responses for offline hosted metadata route tests using a stalled sender.
use super::raw_pager::HistoryFetch;
use super::{JoinResult, TelegramClient};
use crate::telegram::types::TranscriptionOutcome;
use grammers_client::client::DialogIter;
use grammers_client::message::Message;
use grammers_client::peer::Peer;
use grammers_client::{InvocationError, tl};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// Scripted Telegram observations supplied to a stalled account.
#[derive(Default)]
pub struct MetadataFixture {
    pub personal_id: Option<Arc<AtomicI64>>,
    pub dialogs: Vec<tl::enums::Chat>,
    /// Strict, ordered folder pages for a temporary joined-list check.
    pub joined_list: Option<JoinedListPages>,
    /// These targets require a session-local access hash on the wire.
    pub cold_group_ids: Vec<i64>,
    pub history: Option<tl::enums::messages::Messages>,
    pub full_info: Option<(String, u64)>,
    pub last_message_date: Option<crate::UtcTimestamp>,
    pub transcription: Option<TranscriptionOutcome>,
    pub discovery: Option<tl::enums::contacts::Found>,
    pub group_probe: Option<Arc<GroupProbeGate>>,
    /// Consume at most one result per authorized join enqueue.
    pub join_results: Option<Arc<Mutex<VecDeque<JoinResult>>>>,
    /// Flip the single target's next membership read to joined.
    pub joined_after: Option<Arc<AtomicBool>>,
}

/// Ordered (folder, reply) fixtures shared with the offline API harness.
pub type JoinedListPages = Arc<Mutex<VecDeque<(Option<i32>, tl::enums::messages::Dialogs)>>>;

/// Pause one membership response while a concurrent owner mutation completes.
#[derive(Default)]
pub struct GroupProbeGate {
    armed: AtomicBool,
    pub entered: Notify,
    pub release: Notify,
}

impl GroupProbeGate {
    pub fn arm(&self) {
        self.armed.store(true, Ordering::Release);
    }
}

impl MetadataFixture {
    pub(super) fn sdk_page(
        &self,
        request: &tl::functions::messages::GetDialogs,
    ) -> tl::enums::messages::Dialogs {
        assert_eq!(request.folder_id, None);
        if let Some(script) = &self.joined_list {
            let (folder, page) = script
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected SDK request");
            assert_eq!(request.folder_id, folder);
            return page;
        }
        let dialogs = self
            .dialogs
            .iter()
            .map(|chat| {
                let tl::enums::Dialog::Dialog(mut row) = group_dialog(chat.id()) else {
                    unreachable!()
                };
                if matches!(
                    chat,
                    tl::enums::Chat::Chat(_)
                        | tl::enums::Chat::Empty(_)
                        | tl::enums::Chat::Forbidden(_)
                ) {
                    row.peer = tl::types::PeerChat { chat_id: chat.id() }.into();
                }
                row.into()
            })
            .collect();
        tl::types::messages::Dialogs {
            dialogs,
            chats: self.dialogs.clone(),
            users: vec![],
            messages: vec![],
        }
        .into()
    }

    pub(super) fn group_dialogs(&self, folder: i32) -> tl::enums::messages::Dialogs {
        let chats = if folder == 0 {
            self.dialogs.clone()
        } else {
            vec![]
        };
        let dialogs = chats
            .iter()
            .filter_map(|row| match row {
                tl::enums::Chat::Channel(c) => Some(group_dialog(c.id)),
                _ => None,
            })
            .collect();
        tl::types::messages::Dialogs {
            dialogs,
            chats,
            messages: vec![],
            users: vec![],
        }
        .into()
    }

    pub(super) async fn wait_for_group_probe(&self) {
        if let Some(gate) = &self.group_probe
            && gate.armed.swap(false, Ordering::AcqRel)
        {
            let release = gate.release.notified();
            gate.entered.notify_one();
            release.await;
        }
    }
}

/// Make an ordinary channel dialog with a synthetic top message ID.
pub fn group_dialog(id: i64) -> tl::enums::Dialog {
    tl::types::Dialog {
        peer: tl::types::PeerChannel { channel_id: id }.into(),
        pinned: false,
        unread_mark: false,
        view_forum_as_messages: false,
        top_message: 7,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        unread_count: 0,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: tl::types::PeerNotifySettings {
            show_previews: None,
            silent: None,
            mute_until: None,
            ios_sound: None,
            android_sound: None,
            other_sound: None,
            stories_muted: None,
            stories_hide_sender: None,
            stories_ios_sound: None,
            stories_android_sound: None,
            stories_other_sound: None,
        }
        .into(),
        pts: Some(100),
        draft: None,
        folder_id: None,
        ttl_period: None,
    }
    .into()
}

impl TelegramClient {
    /// Install fixture observations before seeding the account registry.
    pub fn set_metadata_fixture(&mut self, data: MetadataFixture) {
        self.metadata_fixture = Some(data);
    }

    /// Record a Premium observation in the account cache used by transcription.
    pub async fn set_fixture_premium(&self, premium: bool) {
        let mut status = self.account_status.write().await;
        status.authorized = true;
        status.premium = Some(premium);
    }

    pub(super) fn fixture_dialogs(&self, live: DialogIter) -> Dialogs {
        match &self.metadata_fixture {
            Some(data) => Dialogs::Fixture(
                data.dialogs
                    .iter()
                    .map(|chat| Peer::from_raw(&self.client, chat.clone()))
                    .collect::<Vec<_>>()
                    .into_iter(),
            ),
            None => Dialogs::Live(Box::new(live)),
        }
    }
}

pub(super) enum Dialogs {
    Fixture(std::vec::IntoIter<Peer>),
    Live(Box<DialogIter>),
}

pub(super) struct Observation {
    peer: Peer,
    pub(super) last_message: Option<Message>,
}

impl Observation {
    pub(super) fn peer(&self) -> &Peer {
        &self.peer
    }
}

impl Dialogs {
    pub(super) async fn next(&mut self) -> Result<Option<Observation>, InvocationError> {
        match self {
            Self::Fixture(rows) => Ok(rows.next().map(|peer| Observation {
                peer,
                last_message: None,
            })),
            Self::Live(live) => Ok(live.next().await?.map(|row| Observation {
                peer: row.peer,
                last_message: row.last_message,
            })),
        }
    }
}

impl HistoryFetch for &TelegramClient {
    async fn fetch(
        &mut self,
        request: &tl::functions::messages::GetHistory,
    ) -> Result<tl::enums::messages::Messages, InvocationError> {
        if let Some(page) = self
            .metadata_fixture
            .as_ref()
            .and_then(|fixture| fixture.history.as_ref())
        {
            return Ok(page.clone());
        }
        self.client.invoke(request).await
    }
}

impl MetadataFixture {
    pub(super) fn resolve_group_name(
        &self,
        name: &str,
    ) -> Result<tl::enums::contacts::ResolvedPeer, InvocationError> {
        let chats: Vec<_> = self
            .dialogs
            .iter()
            .filter(|row| {
                matches!(row,tl::enums::Chat::Channel(c)
            if c.username.as_deref().is_some_and(|s|s.eq_ignore_ascii_case(name)))
            })
            .cloned()
            .collect();
        let Some(tl::enums::Chat::Channel(c)) = chats.first() else {
            return Err(InvocationError::Rpc(grammers_mtsender::RpcError {
                code: 400,
                name: "USERNAME_NOT_OCCUPIED".into(),
                value: None,
                caused_by: None,
            }));
        };
        Ok(tl::types::contacts::ResolvedPeer {
            peer: tl::types::PeerChannel { channel_id: c.id }.into(),
            chats,
            users: vec![],
        }
        .into())
    }

    pub(super) fn group_rows(
        &self,
        peer: grammers_session::types::PeerId,
    ) -> tl::enums::messages::Chats {
        let mut chats: Vec<_> = self
            .dialogs
            .iter()
            .filter(|row| match row {
                tl::enums::Chat::Channel(c) => Some(c.id) == peer.bare_id(),
                tl::enums::Chat::ChannelForbidden(c) => Some(c.id) == peer.bare_id(),
                _ => false,
            })
            .cloned()
            .collect();
        if let [tl::enums::Chat::Channel(group)] = chats.as_mut_slice()
            && self
                .joined_after
                .as_ref()
                .is_some_and(|joined| joined.load(Ordering::Acquire))
        {
            group.left = false;
        }
        tl::types::messages::Chats { chats }.into()
    }
}
