//! Domain types for Telegram entities.
//!
//! This module provides type-safe wrappers for Telegram IDs, validated string types,
//! media enums, and request/response structures.
//!
//! ## Module Organization
//! - `ids` - Type-safe ID wrappers (ChannelId, MessageId, UserId)
//! - `names` - Validated string types (Username, ChannelName)
//! - `media` - Media type enums (MediaType, MediaFilter)
//! - `entities` - Domain entities (Message, Channel)
//! - `params` - Request/response types (SearchParams, HistoryParams, SearchResult)

pub mod account;
pub mod entities;
pub mod ids;
pub mod media;
pub mod names;
pub mod params;
pub mod sending;
pub mod stats;
pub mod transcription;

pub use crate::UtcTimestamp;
pub use account::AccountStatus;

// Re-export all public types for convenience
pub use entities::{
    AlbumInfo, Channel, ChannelIdentity, ChannelPage, ChannelResolution, ChatType, ForwardInfo,
    LinkPreview, Message, MessageBatch, MessageReaction,
};
pub use ids::{ChannelId, MessageId, PeerNamespace, UserId};
pub use media::{
    AudioInfo, AudioKind, DocumentInfo, MediaBatch, MediaDownload, MediaFetchError,
    MediaFetchOutcome, MediaFilter, MediaType, OriginalMediaFile, PollInfo, PollOption,
    SizeCandidate, VideoInfo, VideoKind,
};
pub use names::{ChannelName, Username};
pub use params::{HistoryParams, QueryMetadata, SearchParams, SearchResult};
pub use stats::{ChannelStats, StatsSample};
pub use transcription::{TranscriptionOutcome, TranscriptionState};
