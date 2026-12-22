//! Optional timing for the existing bounded SDK queue. No extra reader or queue.

use crate::UtcTimestamp;
use grammers_client::tl;
use grammers_session::updates::{State, UpdatesLike};
use std::collections::HashSet;
use std::time::{Instant, SystemTime};
use tokio::sync::mpsc;

/// Paired clocks for joining logs and measuring intervals without wall-clock drift.
#[derive(Clone, Copy)]
pub struct ReceiptTime {
    /// The UTC time at the boundary.
    pub utc: UtcTimestamp,
    /// The process-local clock at the same boundary.
    pub monotonic: Instant,
}

/// Timing of a live SDK envelope, when its group additions can be attributed.
#[derive(Clone, Copy)]
pub struct UpdateReceipt {
    /// Completion of the read that yielded the update, only in the instrumented SDK.
    pub socket_read: Option<ReceiptTime>,
    /// First receipt by the account reader, before membership checks and sequencing.
    pub dequeued: ReceiptTime,
}

// Both builds preserve the SDK channel capacity, ordering and drop behavior.
// The diagnostic sender attaches the clocks to the very same queue item.
type TimedUpdate = (UpdatesLike, Option<(SystemTime, Instant)>);

pub(crate) enum UpdateInbox {
    Standard(mpsc::Receiver<UpdatesLike>),
    Timed(mpsc::Receiver<TimedUpdate>),
}

impl From<mpsc::Receiver<UpdatesLike>> for UpdateInbox {
    fn from(rx: mpsc::Receiver<UpdatesLike>) -> Self {
        Self::Standard(rx)
    }
}

impl From<mpsc::Receiver<TimedUpdate>> for UpdateInbox {
    fn from(rx: mpsc::Receiver<TimedUpdate>) -> Self {
        Self::Timed(rx)
    }
}

impl UpdateInbox {
    pub(super) async fn recv(
        &mut self,
        measure: bool,
    ) -> Option<(UpdatesLike, Option<UpdateReceipt>)> {
        let (update, stamp) = match self {
            Self::Standard(rx) => (rx.recv().await?, None),
            Self::Timed(rx) => rx.recv().await?,
        };
        let receipt = measure.then(|| UpdateReceipt {
            dequeued: ReceiptTime {
                utc: UtcTimestamp::now(),
                monotonic: Instant::now(),
            },
            socket_read: stamp.and_then(|(wall, monotonic)| {
                UtcTimestamp::try_from(wall)
                    .ok()
                    .map(|utc| ReceiptTime { utc, monotonic })
            }),
        });
        Some((update, receipt))
    }
}

// MessageBoxes can release a buffered addition while processing a DIFFERENT
// envelope. A mixed batch is safer to leave unattributed. Nothing here survives
// the single call to process_updates or holds message text or author data.
#[derive(Eq, Hash, PartialEq)]
struct Addition {
    channel: bool,
    group: i64,
    id: i32,
    pts: i32,
}

fn addition(update: &tl::enums::Update) -> Option<Addition> {
    let (message, pts) = match update {
        tl::enums::Update::NewChannelMessage(u) => (&u.message, u.pts),
        tl::enums::Update::NewMessage(u) => (&u.message, u.pts),
        _ => return None,
    };
    let tl::enums::Message::Message(m) = message else {
        return None;
    };
    let (channel, group) = match &m.peer_id {
        tl::enums::Peer::Chat(peer) => (false, peer.chat_id),
        tl::enums::Peer::Channel(peer) => (true, peer.channel_id),
        _ => return None,
    };
    Some(Addition {
        channel,
        group,
        id: m.id,
        pts,
    })
}

pub(super) struct IncomingAdditions(HashSet<Addition>);

impl IncomingAdditions {
    pub(super) fn short_chat(chat_id: i64, id: i32, pts: i32) -> Self {
        Self(HashSet::from([Addition {
            channel: false,
            group: chat_id,
            id,
            pts,
        }]))
    }

    pub(super) fn from_updates(updates: &[tl::enums::Update]) -> Self {
        Self(updates.iter().filter_map(addition).collect())
    }

    pub(super) fn matches(&self, batch: &[(tl::enums::Update, State)]) -> bool {
        batch
            .iter()
            .filter_map(|(update, _)| addition(update))
            .all(|key| self.0.contains(&key))
    }
}
