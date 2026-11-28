use super::*;
use serde_json::{Value, json};
use telegram_core::test_helpers::raw_tl_channel;

async fn capture_text(
    capture: &Capture,
    id: i32,
    sender: Option<tl::enums::Peer>,
    edit: bool,
    users: &[tl::enums::User],
    chats: &[tl::enums::Chat],
) {
    let mut raw = message(CHAT, id, "Pickup");
    raw.from_id = sender;
    raw.edit_date = edit.then_some(1_700_000_001);
    // These peers are never evidence about who sent the group message.
    raw.reply_to = Some(reply(Some(peer(SUPERGROUP))));
    raw.fwd_from = Some(
        tl::types::MessageFwdHeader {
            imported: false,
            saved_out: false,
            from_id: Some(peer(CHAT)),
            from_name: Some("Forwarded".into()),
            date: raw.date,
            channel_post: None,
            post_author: None,
            saved_from_peer: None,
            saved_from_msg_id: None,
            saved_from_id: None,
            saved_from_name: None,
            saved_date: None,
            psa_type: None,
        }
        .into(),
    );
    capture
        .observe(&[frame(update(raw, CHAT, id, edit))], users, chats, false)
        .await
        .expect("capture text");
}

fn author_json(kind: &str, id: Option<&str>, name: Option<&str>, username: Option<&str>) -> Value {
    json!({"kind": kind, "user_id": id, "display_name": name, "username": username})
}

fn handle(name: &str, active: bool) -> tl::enums::Username {
    tl::types::Username {
        editable: false,
        active,
        deletable: false,
        expired: false,
        username: name.into(),
    }
    .into()
}

#[tokio::test]
async fn retried_message_preceding_a_rename_keeps_its_original_snapshot() {
    let (root, journal, capture) = fixture().await;
    let user = raw_tl_user(5, Some("Before"), None, None).into();
    capture.observe(&[], &[user], &[], false).await.unwrap();
    let updates = [
        frame(update(message(CHAT, 1, "First"), CHAT, 1, false)),
        frame(
            tl::types::UpdateUserName {
                user_id: 5,
                first_name: "After".into(),
                last_name: String::new(),
                usernames: vec![],
            }
            .into(),
        ),
    ];
    let db = libsql::Builder::new_local(root.path().join("group-journal.db"))
        .build()
        .await
        .unwrap()
        .connect()
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_write BEFORE INSERT ON group_entries
                      BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
    )
    .await
    .unwrap();
    assert!(capture.observe(&updates, &[], &[], false).await.is_err());
    db.execute_batch("DROP TRIGGER fail_write").await.unwrap();
    capture.observe(&updates, &[], &[], false).await.unwrap();
    let replay = page(&journal, CHAT).await;
    let event = serde_json::to_value(&replay.entries[0].change).unwrap();
    assert_eq!(event["author"]["display_name"], "Before");
}

#[tokio::test]
async fn ordered_name_updates_preserve_contact_names_and_unknown_classification() {
    let (_root, journal, capture) = fixture().await;
    let user_id = 5;
    let user = || Some(tl::types::PeerUser { user_id }.into());
    let renamed = |name: &str, handles: Vec<tl::enums::Username>| {
        frame(
            tl::types::UpdateUserName {
                user_id,
                first_name: name.into(),
                last_name: String::new(),
                usernames: handles,
            }
            .into(),
        )
    };
    let text = |id| frame(update(message(CHAT, id, "Pickup"), CHAT, id, false));
    capture
        .observe(
            &[
                renamed("Mina", vec![handle("old", false), handle("mina", true)]),
                text(1),
                renamed("Mina Ortiz", vec![]),
                text(2),
            ],
            &[],
            &[],
            false,
        )
        .await
        .unwrap();
    let mut contact = raw_tl_user(user_id, Some("Dispatcher"), None, None);
    contact.contact = true;
    contact.usernames = Some(vec![handle("stale", false), handle("dispatcher", true)]);
    capture_text(&capture, 3, user(), true, &[contact.into()], &[]).await;
    capture
        .observe(
            &[renamed("Mina Public", vec![handle("new_dispatcher", true)])],
            &[],
            &[],
            false,
        )
        .await
        .unwrap();
    capture_text(&capture, 4, user(), true, &[], &[]).await;
    let mut channel = raw_tl_channel(42, "Dispatch", None);
    channel.usernames = Some(vec![handle("old_channel", false), handle("fleet", true)]);
    capture_text(
        &capture,
        5,
        Some(peer(SUPERGROUP)),
        true,
        &[],
        &[channel.into()],
    )
    .await;
    let authors = page(&journal, CHAT)
        .await
        .entries
        .into_iter()
        .map(|e| serde_json::to_value(e.change).unwrap()["author"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        authors,
        [
            author_json("unknown", Some("5"), Some("Mina"), Some("mina")),
            author_json("unknown", Some("5"), Some("Mina Ortiz"), None),
            author_json("user", Some("5"), Some("Dispatcher"), Some("dispatcher")),
            author_json(
                "user",
                Some("5"),
                Some("Dispatcher"),
                Some("new_dispatcher")
            ),
            author_json("chat", None, Some("Dispatch"), Some("fleet")),
        ]
    );
}

#[tokio::test]
async fn captures_cached_and_replaced_profiles_only_within_the_linked_generation() {
    let (_root, journal, capture) = fixture().await;
    let other = Capture::new(
        Arc::clone(&journal),
        "other-link".into(),
        [(CHAT, FIRST)].into(),
        [CHAT].into(),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
    );
    other.started().await.expect("start other account");
    let user = || Some(tl::types::PeerUser { user_id: 42 }.into());
    let mut bot = raw_tl_user(42, Some("Original"), None, Some("first_bot"));
    bot.bot = true;
    let channel = raw_tl_channel(42, "Dispatch", Some("dispatch"));
    let basic = tl::types::ChatForbidden {
        id: 42,
        title: "Basic".into(),
    };
    // Learn profiles in a batch with no captured messages. All three peers share a bare ID.
    capture
        .observe(
            &[],
            &[bot.clone().into()],
            &[basic.into(), channel.into()],
            true,
        )
        .await
        .expect("observe profiles");
    let empty = tl::types::UserEmpty { id: 42 };
    capture_text(&capture, 1, user(), false, &[empty.into()], &[]).await;
    capture_text(&capture, 2, Some(peer(SUPERGROUP)), true, &[], &[]).await;
    capture_text(&capture, 3, Some(peer(CHAT)), true, &[], &[]).await;
    capture_text(&capture, 4, None, true, &[], &[]).await;
    let mut minimal = bot.clone();
    minimal.min = true;
    minimal.first_name = Some("Minimal".into());
    minimal.username = None;
    capture_text(&capture, 5, user(), true, &[minimal.into()], &[]).await;
    bot.first_name = Some("Updated".into());
    bot.username = None;
    capture_text(&capture, 6, user(), true, &[bot.into()], &[]).await;
    capture_text(&capture, 7, user(), true, &[], &[]).await;
    capture_text(&other, 1, user(), true, &[], &[]).await;

    let captured: Vec<_> = page(&journal, CHAT)
        .await
        .entries
        .into_iter()
        .map(|entry| serde_json::to_value(entry.change).expect("change JSON")["author"].clone())
        .collect();
    let old = author_json("bot", Some("42"), Some("Original"), Some("first_bot"));
    let new = author_json("bot", Some("42"), Some("Updated"), None);
    assert_eq!(
        captured,
        vec![
            old.clone(),
            author_json("chat", None, Some("Dispatch"), Some("dispatch")),
            author_json("chat", None, Some("Basic"), None),
            author_json("unknown", None, None, None),
            old,
            new.clone(),
            new
        ]
    );
    let PageResult::Page(other_page) = journal
        .page("other-link", "owner-2", "chat:42", None, 1)
        .await
        .expect("read other account")
    else {
        panic!("expected other page")
    };
    let event = serde_json::to_value(&other_page.entries[0].change).expect("change JSON");
    assert_eq!(
        event["author"],
        author_json("unknown", Some("42"), None, None)
    );
}
