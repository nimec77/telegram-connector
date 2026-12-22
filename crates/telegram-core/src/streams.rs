//! Live Telegram broadcast subscriptions with per-channel starting boundaries.

use crate::UtcTimestamp;
use crate::error::Error;
use crate::telegram::types::{ChannelId, MediaType, MessageId};
use grammers_client::tl;
use serde::{Serialize, Serializer};
use std::time::Duration;

mod queue;
mod reader;
mod receipt;
mod subscription;

pub use grammers_session::types::{
    ChannelState as ChannelCheckpoint, UpdatesState as ReaderCheckpoint,
};
pub use grammers_session::updates::State as UpdatePosition;
pub use queue::{QueuedEvent, StreamBudget, StreamDiagnostics};
pub(crate) use receipt::UpdateInbox;
pub use receipt::{ReceiptTime, UpdateReceipt};
pub use subscription::{AccountStreams, ChannelSubscription};

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;
#[cfg(test)]
mod tests;

/// Resource limits for subscriptions sharing one account reader.
#[derive(Debug, Clone, Copy)]
pub struct StreamLimits {
    /// Maximum distinct selected channels per subscription.
    pub max_channels: usize,
    /// Maximum pending and active subscriptions for one account.
    pub max_subscriptions: usize,
    /// Maximum queued and in-flight events per subscription.
    pub max_queue_items: usize,
    /// Maximum queued and in-flight encoded bytes per subscription.
    pub max_queue_bytes: usize,
    /// Maximum encoded bytes per event, including SSE framing.
    pub max_event_bytes: usize,
    /// Maximum total setup time, including admission and all channel heads.
    pub setup_timeout: Duration,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            max_channels: 20,
            max_subscriptions: 4,
            max_queue_items: 128,
            max_queue_bytes: 1024 * 1024,
            max_event_bytes: 64 * 1024,
            setup_timeout: Duration::from_secs(30),
        }
    }
}

/// Failure before a live subscription is accepted.
#[derive(Debug, thiserror::Error)]
pub enum SubscribeError {
    /// No channels were requested or the distinct-channel limit was exceeded.
    #[error("Invalid subscription channel selection")]
    InvalidChannels,
    /// The account has reached its subscription count limit.
    #[error("Subscription capacity reached")]
    Capacity,
    /// At least one requested channel lacks current joined broadcast access.
    #[error("Channel unavailable")]
    Ineligible,
    /// Pending events exceeded a queue or event limit before setup finished.
    #[error("Subscription setup queue overflowed")]
    SetupOverflow,
    /// The account's update reader cannot accept this subscription.
    #[error("Channel update reader unavailable")]
    ReaderUnavailable,
    /// The caller cancelled, timed out, or encountered an account operation error.
    #[error(transparent)]
    Operation(#[from] Error),
}

/// The latest visible message captured for one joined channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChannelHead {
    /// Scoped Telegram channel, serialized as a decimal string.
    #[serde(serialize_with = "serialize_channel_id")]
    pub channel_id: ChannelId,
    /// Latest visible message, or null for a confirmed empty channel.
    pub head_message_id: Option<MessageId>,
}

/// A new ordinary message from a subscribed broadcast channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelPost {
    /// Scoped Telegram channel, serialized as a decimal string.
    #[serde(serialize_with = "serialize_channel_id")]
    pub channel_id: ChannelId,
    /// Positive ID within the channel.
    pub message_id: MessageId,
    /// Telegram publication timestamp in UTC.
    pub published_at: UtcTimestamp,
    /// Text or caption. A captionless media post has empty text.
    pub text: String,
    /// Bounded metadata for attached media.
    pub media: Option<ChannelPostMedia>,
    /// Shared album ID, when present, serialized as a decimal string.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_album_id"
    )]
    pub album_id: Option<i64>,
}

/// Scalar metadata already present in an update. Fetch media bytes separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelPostMedia {
    /// Media classification shared with fetched messages.
    pub kind: MediaType,
    /// Original attachment size where available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size_bytes: Option<u64>,
    /// Playback duration when supplied for an audio or video attachment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    /// Video width in pixels when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Video height in pixels when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// The safe cause of a subscription's loss of continuity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionReason {
    /// A subscriber exceeded its queue or encoded event allowance.
    SlowConsumer,
    /// The native reader stopped or observed an unresolved discontinuity.
    UpstreamDisconnected,
    /// Telegram reported that the account lost membership or broadcast access.
    MembershipLost,
    /// The account or service closed the reader.
    ServiceDraining,
}

/// An event in an accepted live subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEvent {
    /// The first event, in the order of the distinct requested channels.
    Ready(Vec<ChannelHead>),
    /// An individual post above its channel's starting boundary.
    Post(ChannelPost),
    /// Best-effort terminal notification. EOF also ends continuity.
    Interrupted(InterruptionReason),
}

/// Account session seam for current membership and authoritative head reads.
#[doc(hidden)]
#[async_trait::async_trait]
pub trait ChannelHeadLookup: Send + Sync {
    /// Verify every requested channel and return one head per channel in input order.
    ///
    /// # Errors
    /// Returns channel-unavailable when the account lacks joined broadcast access,
    /// or an operation error when the lookup cannot establish the channel's state.
    async fn channel_heads(&self, channels: &[ChannelId]) -> Result<Vec<ChannelHead>, Error>;
}

/// The exclusive Telegram position used to request a difference. Synthetic
/// message snapshots in that response have no individual Telegram PTS.
#[derive(Clone, Copy)]
pub enum DifferenceStart {
    /// Account-wide common message box (basic chats and private messages).
    Common(i32),
    /// One supergroup or broadcast channel message box.
    Channel { id: i64, pts: i32 },
}

/// A durable consumer of ordered batches from the same reader as channel SSE.
#[async_trait::async_trait]
pub trait UpdateObserver: Send + Sync {
    /// Configured supergroup IDs whose Telegram checkpoints should survive restarts.
    fn channels(&self) -> &[i64] {
        &[]
    }

    /// Subscribe to recording selection changes on a shared reader. An inner
    /// `None` disables recording and leaves ordinary live subscriptions running.
    /// A present empty list selects basic groups without supergroup checkpoints.
    fn channel_updates(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<Option<Vec<ChannelCheckpoint>>>> {
        None
    }

    /// Begin one reader lifetime or apply a changed recording selection.
    ///
    /// # Errors
    /// Fails if the consumer cannot establish a durable starting boundary.
    async fn started(&self) -> Result<(), Error>;

    /// Activate recordings at the reader's actual positions. A consumer can
    /// mark a gap if the reader already passed a newly selected group's floor.
    ///
    /// # Errors
    /// Fails if the consumer cannot commit the starting boundary.
    async fn started_at(&self, _checkpoint: &ReaderCheckpoint) -> Result<(), Error> {
        self.started().await
    }

    /// Commit one batch before the reader saves its Telegram checkpoint. Repeated
    /// delivery is possible after recovery. `recovering` denotes startup catch-up.
    ///
    /// # Errors
    /// Fails if any selected update could not be durably recorded.
    async fn observe(
        &self,
        updates: &[(tl::enums::Update, UpdatePosition)],
        users: &[tl::enums::User],
        chats: &[tl::enums::Chat],
        recovering: bool,
    ) -> Result<(), Error>;

    /// Observe an ordered batch with the source position of any difference.
    ///
    /// # Errors
    /// Fails if the selected changes cannot be committed.
    async fn observe_from(
        &self,
        updates: &[(tl::enums::Update, UpdatePosition)],
        users: &[tl::enums::User],
        chats: &[tl::enums::Chat],
        recovering: bool,
        _start: Option<DifferenceStart>,
    ) -> Result<(), Error> {
        self.observe(updates, users, chats, recovering).await
    }

    /// Opt into live batch attribution. Existing consumers incur no identity matching.
    fn wants_receipt(&self) -> bool {
        false
    }

    /// Observe a batch with its optional live receipt. Recovered and mixed batches
    /// never inherit the timestamp of a different socket envelope.
    ///
    /// # Errors
    /// Fails if the observer could not commit selected changes.
    async fn observe_received(
        &self,
        updates: &[(tl::enums::Update, UpdatePosition)],
        users: &[tl::enums::User],
        chats: &[tl::enums::Chat],
        recovering: bool,
        start: Option<DifferenceStart>,
        _receipt: Option<UpdateReceipt>,
    ) -> Result<(), Error> {
        self.observe_from(updates, users, chats, recovering, start)
            .await
    }

    /// Mark uncertainty for the affected channel or for the entire account.
    ///
    /// # Errors
    /// Fails if the consumer cannot persist the coverage marker.
    async fn disconnected(
        &self,
        channel_id: Option<i64>,
        journal_failure: bool,
    ) -> Result<(), Error>;

    /// Suspend a supergroup after an authoritative Telegram rejection.
    ///
    /// # Errors
    /// Fails if the consumer cannot persist the coverage marker.
    async fn membership_lost(&self, channel_id: i64) -> Result<(), Error> {
        self.disconnected(Some(channel_id), false).await
    }

    /// Inspect evidence of lost group access before ordering a socket envelope.
    ///
    /// # Errors
    /// Fails if the consumer cannot apply the membership change.
    async fn observe_socket_membership(&self, _chats: &[tl::enums::Chat]) -> Result<(), Error> {
        Ok(())
    }
}

fn serialize_channel_id<S: Serializer>(id: &ChannelId, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

fn serialize_album_id<S: Serializer>(id: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
    match id {
        Some(id) => serializer.collect_str(id),
        None => serializer.serialize_none(),
    }
}

pub(crate) fn broadcast_membership(chat: &tl::enums::Chat) -> Option<(ChannelId, bool)> {
    let (id, joined) = match chat {
        tl::enums::Chat::Channel(channel) if !channel.min => (
            channel.id,
            channel.broadcast
                && !channel.left
                && !channel.megagroup
                && !channel.gigagroup
                && !channel.monoforum,
        ),
        tl::enums::Chat::ChannelForbidden(channel) => (channel.id, false),
        _ => return None,
    };
    Some((ChannelId::new(id).ok()?, joined))
}
