//! Shared test helpers for creating test fixtures.
//!
//! This module provides factory functions for creating domain objects in tests,
//! reducing duplication across test files.

use crate::UtcTimestamp;
use crate::telegram::types::{
    Channel, ChannelId, ChannelName, ChatType, ForwardInfo, LinkPreview, MediaType, Message,
    MessageId, QueryMetadata, SearchResult, Username,
};
use grammers_client::tl;

/// Create a test message with commonly used defaults.
///
/// # Arguments
/// * `id` - Message ID (positive integer)
/// * `text` - Message text content
/// * `channel_id` - Channel ID (positive integer)
///
/// # Example
/// ```ignore
/// let msg = create_test_message(1, "Hello world", 100);
/// assert_eq!(msg.text, "Hello world");
/// ```
pub fn create_test_message(id: i64, text: &str, channel_id: i64) -> Message {
    Message {
        peer_namespace: Some(crate::telegram::types::PeerNamespace::Channel),
        id: MessageId::new(id).expect("Test message ID must be positive"),
        channel_id: ChannelId::new(channel_id).expect("Test channel ID must be positive"),
        channel_name: ChannelName::new("Test Channel").expect("Valid channel name"),
        channel_username: Some(Username::new("testchannel").expect("Valid username")),
        text: text.to_string(),
        timestamp: UtcTimestamp::now(),
        sender_id: None,
        sender_name: None,
        has_media: false,
        media_type: MediaType::None,
        forwarded_from: None,
        link_preview: None,
        views: None,
        forwards: None,
        reply_to_message_id: None,
        video_info: None,
        audio_info: None,
        document_info: None,
        poll_info: None,
        grouped_id: None,
        link: format!("https://t.me/testchannel/{}", id),
        reactions: None,
        reactions_total: None,
        album: None,
    }
}

/// Forward fixture with full attribution, as the envelope-enriched
/// conversion now produces it.
pub fn create_test_message_with_enriched_forward(
    id: i64,
    text: &str,
    channel_id: i64,
    forwarded_channel_id: i64,
) -> Message {
    let mut msg = create_test_message(id, text, channel_id);
    msg.forwarded_from = Some(ForwardInfo {
        channel_id: Some(
            ChannelId::new(forwarded_channel_id)
                .expect("Test forwarded channel ID must be positive"),
        ),
        channel_name: Some(ChannelName::new("Военкор").expect("valid name")),
        channel_username: Some(Username::new("voenkor_ru").expect("valid username")),
        sender_name: None,
        post_author: Some("И. Петров".to_string()),
        original_date: None,
        original_message_id: Some(MessageId::new(1863).expect("valid id")),
    });
    msg
}

/// Create a test message carrying a link preview.
pub fn create_test_message_with_link_preview(
    id: i64,
    text: &str,
    channel_id: i64,
    url: &str,
) -> Message {
    let mut msg = create_test_message(id, text, channel_id);
    msg.link_preview = Some(LinkPreview {
        url: url.to_string(),
        site_name: None,
        title: None,
        description: None,
    });
    msg
}

/// Create a test channel with commonly used defaults.
///
/// # Arguments
/// * `id` - Channel ID (positive integer)
/// * `username` - Channel username (5-32 alphanumeric chars)
///
/// # Example
/// ```ignore
/// let channel = create_test_channel(100, "technews");
/// assert_eq!(channel.username.as_ref().unwrap().as_str(), "technews");
/// ```
pub fn create_test_channel(id: i64, username: &str) -> Channel {
    Channel {
        peer_namespace: Some(crate::telegram::types::PeerNamespace::Channel),
        id: ChannelId::new(id).expect("Test channel ID must be positive"),
        name: ChannelName::new(format!("Channel {}", username)).expect("Valid channel name"),
        username: Some(Username::new(username).expect("Valid username")),
        chat_type: ChatType::Channel,
        description: Some(format!("Description for {}", username)),
        member_count: Some(1000),
        is_verified: false,
        is_public: true,
        is_subscribed: true,
        last_message_date: Some(UtcTimestamp::now()),
    }
}

/// Create a test channel with custom member count and verification status.
pub fn create_test_channel_detailed(
    id: i64,
    username: &str,
    name: &str,
    member_count: u64,
    is_verified: bool,
) -> Channel {
    Channel {
        peer_namespace: Some(crate::telegram::types::PeerNamespace::Channel),
        id: ChannelId::new(id).expect("Test channel ID must be positive"),
        name: ChannelName::new(name).expect("Valid channel name"),
        username: Some(Username::new(username).expect("Valid username")),
        chat_type: ChatType::Channel,
        description: None,
        member_count: Some(member_count),
        is_verified,
        is_public: true,
        is_subscribed: true,
        last_message_date: None,
    }
}

/// Create a test channel with an explicit display name and subscription
/// state (fixed username "testchannel").
pub fn create_test_channel_named(id: i64, name: &str, is_subscribed: bool) -> Channel {
    Channel {
        peer_namespace: Some(crate::telegram::types::PeerNamespace::Channel),
        id: ChannelId::new(id).expect("Test channel ID must be positive"),
        name: ChannelName::new(name).expect("Valid channel name"),
        username: Some(Username::new("testchannel").expect("Valid username")),
        chat_type: ChatType::Channel,
        description: Some("Test channel".to_string()),
        member_count: Some(1000),
        is_verified: false,
        is_public: true,
        is_subscribed,
        last_message_date: None,
    }
}

/// Create a test search result with the given messages.
pub fn create_test_search_result(
    messages: Vec<Message>,
    query: &str,
    channels_in_results: u32,
) -> SearchResult {
    SearchResult {
        returned: messages.len() as u64,
        has_more: false,
        search_time_ms: 100,
        query_metadata: QueryMetadata {
            query: query.to_string(),
            window_from: UtcTimestamp::now() - jiff::SignedDuration::from_hours(48),
            window_to: None,
            channels_scanned: Some(channels_in_results),
            channels_in_results,
            timed_out: false,
            partial: false,
            pages_fetched: 0,
            messages_scanned: 0,
        },
        messages,
    }
}

/// Create an empty search result.
pub fn create_empty_search_result(query: &str) -> SearchResult {
    create_test_search_result(vec![], query, 0)
}

/// Generate an in-memory JPEG with a noisy gradient (compresses poorly, so
/// payload-cap tests can trigger the shrink loop with a small cap).
pub fn create_test_jpeg(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            (x % 256) as u8,
            (y % 256) as u8,
            ((x * 7 + y * 13) % 256) as u8,
        ])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut buf, 90,
        ))
        .expect("test JPEG encoding cannot fail");
    buf.into_inner()
}

/// A minimal full channel with no optional fields and no linked discussion.
pub(crate) fn raw_tl_channel_full(id: i64) -> tl::types::ChannelFull {
    use tl::{Deserializable as _, Identifiable as _, Serializable as _};

    let mut bytes = Vec::new();
    let mut write = |part: &[u8]| bytes.extend_from_slice(part);
    0_u32.serialize(&mut write); // flags
    0_u32.serialize(&mut write); // flags2
    id.serialize(&mut write);
    String::new().serialize(&mut write);
    for _ in 0..3 {
        0_i32.serialize(&mut write); // inbox, outbox, unread count
    }
    tl::types::PhotoEmpty::CONSTRUCTOR_ID.serialize(&mut write);
    0_i64.serialize(&mut write);
    tl::types::PeerNotifySettings::CONSTRUCTOR_ID.serialize(&mut write);
    0_u32.serialize(&mut write);
    Vec::<tl::enums::BotInfo>::new().serialize(&mut write);
    1_i32.serialize(&mut write); // pts
    tl::types::ChannelFull::from_bytes(&bytes).expect("minimal full channel")
}

/// Current member without administrative or restricted rights.
pub(crate) fn raw_tl_self_participant(user_id: i64) -> tl::types::ChannelParticipantSelf {
    tl::types::ChannelParticipantSelf {
        via_request: false,
        user_id,
        inviter_id: 103,
        date: 1_700_000_000,
        subscription_until_date: None,
        rank: None,
    }
}

/// Raw TL channel for envelope fixtures: every flag false, every optional not
/// listed below `None` — the same convention as `public_channel_peer` in the
/// converter tests.
pub fn raw_tl_channel(id: i64, title: &str, username: Option<&str>) -> tl::types::Channel {
    tl::types::Channel {
        creator: false,
        left: false,
        broadcast: true,
        verified: false,
        megagroup: false,
        restricted: false,
        signatures: false,
        min: false,
        scam: false,
        has_link: false,
        has_geo: false,
        slowmode_enabled: false,
        call_active: false,
        call_not_empty: false,
        fake: false,
        gigagroup: false,
        noforwards: false,
        join_to_send: false,
        join_request: false,
        forum: false,
        stories_hidden: false,
        stories_hidden_min: false,
        stories_unavailable: true,
        signature_profiles: false,
        autotranslation: false,
        broadcast_messages_allowed: false,
        monoforum: false,
        forum_tabs: false,
        forum_sidebar: false,
        in_news: false,
        pinned_msg_id: None,
        id,
        access_hash: Some(0),
        title: title.to_string(),
        username: username.map(|u| u.to_string()),
        photo: tl::enums::ChatPhoto::Empty,
        date: 0,
        restriction_reason: None,
        admin_rights: None,
        banned_rights: None,
        default_banned_rights: None,
        participants_count: None,
        usernames: None,
        stories_max_id: None,
        color: None,
        profile_color: None,
        emoji_status: None,
        level: None,
        subscription_until_date: None,
        bot_verification_icon: None,
        send_paid_messages_stars: None,
        linked_monoforum_id: None,
        linked_community_id: None,
    }
}

/// Raw TL community (channel-namespace group) for envelope fixtures.
pub fn raw_tl_community(id: i64, title: &str) -> tl::types::Community {
    tl::types::Community {
        creator: false,
        left: false,
        min: false,
        collapsed_in_dialogs: false,
        id,
        access_hash: Some(0),
        title: title.to_string(),
        photo: tl::enums::ChatPhoto::Empty,
        date: 0,
        admin_rights: None,
        default_banned_rights: None,
    }
}

/// Raw TL user for envelope fixtures. Same convention (the TL `self` field is
/// named `is_self` in generated Rust).
pub fn raw_tl_user(
    id: i64,
    first: Option<&str>,
    last: Option<&str>,
    username: Option<&str>,
) -> tl::types::User {
    tl::types::User {
        is_self: false,
        contact: false,
        mutual_contact: false,
        deleted: false,
        bot: false,
        bot_chat_history: false,
        bot_nochats: false,
        verified: false,
        restricted: false,
        min: false,
        bot_inline_geo: false,
        support: false,
        scam: false,
        apply_min_photo: false,
        fake: false,
        bot_attach_menu: false,
        premium: false,
        attach_menu_enabled: false,
        bot_can_edit: false,
        close_friend: false,
        stories_hidden: false,
        stories_unavailable: true,
        contact_require_premium: false,
        bot_business: false,
        bot_has_main_app: false,
        bot_forum_view: false,
        bot_forum_sidebar: false,
        bot_forum_can_manage_topics: false,
        bot_can_manage_bots: false,
        bot_guestchat: false,
        bot_guard: false,
        id,
        access_hash: Some(0),
        first_name: first.map(|s| s.to_string()),
        last_name: last.map(|s| s.to_string()),
        username: username.map(|s| s.to_string()),
        phone: None,
        photo: None,
        status: None,
        bot_info_version: None,
        restriction_reason: None,
        bot_inline_placeholder: None,
        lang_code: None,
        emoji_status: None,
        usernames: None,
        stories_max_id: None,
        color: None,
        profile_color: None,
        bot_active_users: None,
        bot_verification_icon: None,
        send_paid_messages_stars: None,
        linked_community_id: None,
    }
}

/// Raw-TL message for pager/envelope tests.
pub fn raw_tl_message(id: i32, date: i32, channel_id: i64) -> tl::enums::Message {
    tl::enums::Message::Service(tl::types::MessageService {
        out: false,
        mentioned: false,
        media_unread: false,
        reactions_are_possible: false,
        silent: false,
        post: true,
        legacy: false,
        id,
        from_id: None,
        peer_id: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id }),
        saved_peer_id: None,
        reply_to: None,
        date,
        action: tl::enums::MessageAction::Empty,
        reactions: None,
        ttl_period: None,
    })
}

/// Plain raw message carrying a `grouped_id`, for album-path tests.
/// `raw_tl_message` above builds a `MessageService`, which has no
/// `grouped_id` field at all, so the album path is unreachable through it —
/// this is a plain `tl::types::Message` instead.
pub fn raw_tl_message_grouped(
    id: i32,
    date: i32,
    channel_id: i64,
    grouped_id: i64,
) -> tl::enums::Message {
    tl::enums::Message::Message(tl::types::Message {
        out: false,
        mentioned: false,
        media_unread: false,
        silent: false,
        post: true,
        from_scheduled: false,
        legacy: false,
        edit_hide: false,
        pinned: false,
        noforwards: false,
        video_processing_pending: false,
        paid_suggested_post_stars: false,
        paid_suggested_post_ton: false,
        invert_media: false,
        offline: false,
        id,
        from_id: None,
        from_boosts_applied: None,
        from_rank: None,
        peer_id: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id }),
        saved_peer_id: None,
        fwd_from: None,
        via_bot_id: None,
        via_business_bot_id: None,
        guestchat_via_from: None,
        reply_to: None,
        date,
        message: String::new(),
        media: None,
        reply_markup: None,
        entities: None,
        views: None,
        forwards: None,
        replies: None,
        edit_date: None,
        post_author: None,
        grouped_id: Some(grouped_id),
        restriction_reason: None,
        ttl_period: None,
        reactions: None,
        quick_reply_shortcut_id: None,
        effect: None,
        factcheck: None,
        report_delivery_until_date: None,
        paid_message_stars: None,
        suggested_post: None,
        schedule_repeat_period: None,
        summary_from_language: None,
        rich_message: None,
    })
}

/// Raw-TL messages.MessagesSlice wrapping the given messages.
pub fn raw_tl_messages_slice(
    messages: Vec<tl::enums::Message>,
    next_rate: Option<i32>,
) -> tl::enums::messages::Messages {
    tl::enums::messages::Messages::Slice(tl::types::messages::MessagesSlice {
        inexact: false,
        count: 1000,
        next_rate,
        offset_id_offset: None,
        search_flood: None,
        messages,
        topics: vec![],
        chats: vec![tl::enums::Chat::Channel(raw_tl_channel(11, "Канал", None))],
        users: vec![],
    })
}

/// A rate limiter that accepts every acquire and swallows refunds — for
/// tests where limiting is not the subject.
pub fn permissive_limiter() -> crate::rate_limiter::MockRateLimiterTrait {
    let mut limiter = crate::rate_limiter::MockRateLimiterTrait::new();
    limiter.expect_acquire().returning(|_| Ok(()));
    limiter.expect_refund().return_const(());
    limiter
}

/// Keep paused Tokio time stationary while awaiting real workers or another runtime.
/// Callers advance virtual time explicitly; dropping the guard also releases its worker.
pub struct ManualClock {
    release: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<tokio::task::JoinHandle<()>>,
}
impl ManualClock {
    pub async fn start() -> Self {
        let (release, wait) = std::sync::mpsc::channel();
        let (started, ready) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            // This real-time bound detects a broken test coordination path. It
            // does not advance or extend any application/virtual deadline.
            assert!(
                !matches!(
                    wait.recv_timeout(std::time::Duration::from_secs(10)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ),
                "manual clock owner did not finish"
            );
        });
        let guard = Self {
            release: Some(release),
            worker: Some(worker),
        };
        ready.await.expect("manual clock worker started");
        guard
    }
    pub async fn finish(mut self) {
        self.release.take();
        self.worker
            .take()
            .expect("clock worker")
            .await
            .expect("clock worker stopped");
    }
}
impl Drop for ManualClock {
    fn drop(&mut self) {
        self.release.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_test_message_works() {
        let msg = create_test_message(1, "Hello", 100);
        assert_eq!(msg.id.get(), 1);
        assert_eq!(msg.text, "Hello");
        assert_eq!(msg.channel_id.get(), 100);
        assert!(!msg.has_media);
    }

    #[test]
    fn create_test_message_with_link_preview_works() {
        let msg = create_test_message_with_link_preview(5, "Link", 100, "https://example.com");
        let preview = msg.link_preview.expect("link preview present");
        assert_eq!(preview.url, "https://example.com");
        assert!(preview.title.is_none());
    }

    #[test]
    fn create_test_channel_works() {
        let channel = create_test_channel(100, "technews");
        assert_eq!(channel.id.get(), 100);
        assert_eq!(channel.username.as_ref().unwrap().as_str(), "technews");
        assert!(channel.is_subscribed);
    }

    #[test]
    fn create_test_channel_detailed_works() {
        let channel =
            create_test_channel_detailed(200, "verified_ch", "Verified Channel", 50000, true);
        assert_eq!(channel.id.get(), 200);
        assert!(channel.is_verified);
        assert_eq!(channel.member_count, Some(50000));
    }

    #[test]
    fn create_test_search_result_works() {
        let msg = create_test_message(1, "Test", 100);
        let result = create_test_search_result(vec![msg], "test query", 5);
        assert_eq!(result.returned, 1);
        assert_eq!(result.query_metadata.query, "test query");
        assert_eq!(result.query_metadata.channels_scanned, Some(5));
        assert_eq!(result.query_metadata.channels_in_results, 5);
    }

    #[test]
    fn create_empty_search_result_works() {
        let result = create_empty_search_result("empty");
        assert_eq!(result.returned, 0);
        assert!(result.messages.is_empty());
    }
}
