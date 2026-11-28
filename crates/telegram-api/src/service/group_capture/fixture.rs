//! Raw Telegram updates shared by capture and loopback HTTP fixtures.

use crate::contracts::groups::GroupRef;
use grammers_client::tl;
use telegram_core::streams::UpdatePosition;
use telegram_core::test_helpers::raw_tl_message_grouped;

pub(super) fn peer(group: GroupRef) -> tl::enums::Peer {
    match group {
        GroupRef::Chat(chat_id) => tl::types::PeerChat { chat_id }.into(),
        GroupRef::Supergroup(channel_id) => tl::types::PeerChannel { channel_id }.into(),
    }
}

pub(in crate::service) fn message(group: GroupRef, id: i32, text: &str) -> tl::types::Message {
    let tl::enums::Message::Message(mut raw) = raw_tl_message_grouped(id, 1_700_000_000, 42, 123)
    else {
        panic!("fixture expects an ordinary message");
    };
    raw.peer_id = peer(group);
    raw.from_id = Some(tl::types::PeerUser { user_id: 5 }.into());
    raw.message = text.into();
    raw.grouped_id = None;
    raw.post = false;
    raw
}

pub(in crate::service) fn update(
    message: tl::types::Message,
    group: GroupRef,
    pts: i32,
    edit: bool,
) -> tl::enums::Update {
    match (group, edit) {
        (GroupRef::Chat(_), false) => tl::types::UpdateNewMessage {
            message: message.into(),
            pts,
            pts_count: 1,
        }
        .into(),
        (GroupRef::Chat(_), true) => tl::types::UpdateEditMessage {
            message: message.into(),
            pts,
            pts_count: 1,
        }
        .into(),
        (GroupRef::Supergroup(_), false) => tl::types::UpdateNewChannelMessage {
            message: message.into(),
            pts,
            pts_count: 1,
        }
        .into(),
        (GroupRef::Supergroup(_), true) => tl::types::UpdateEditChannelMessage {
            message: message.into(),
            pts,
            pts_count: 1,
        }
        .into(),
    }
}

pub(in crate::service) fn frame(update: tl::enums::Update) -> (tl::enums::Update, UpdatePosition) {
    (
        update,
        UpdatePosition {
            date: 0,
            seq: 0,
            message_box: None,
        },
    )
}
