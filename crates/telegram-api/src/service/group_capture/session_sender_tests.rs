use super::*;
use grammers_client::session::Session as _;
use grammers_client::session::types::PeerInfo;
use telegram_core::config::{TelegramConfig, defaults};

#[tokio::test]
async fn cold_capture_uses_generation_session_classification_on_profile_misses() {
    let (root, journal, capture) = fixture().await;
    let settings: TelegramConfig = serde_json::from_value(serde_json::json!({
        "api_id": 1, "session_file": root.path().join("sdk/session.db")
    }))
    .unwrap();
    let search = defaults::default_search_config();
    let seed = TelegramClient::new(&settings, &search).await.unwrap();
    seed.session()
        .cache_peers(vec![
            PeerInfo::User {
                id: 5,
                auth: None,
                bot: Some(true),
                is_self: None,
            },
            PeerInfo::User {
                id: 6,
                auth: None,
                bot: Some(false),
                is_self: Some(true),
            },
        ])
        .await
        .unwrap();
    seed.close().await;
    drop(seed);

    let client = Arc::new(TelegramClient::new(&settings, &search).await.unwrap());
    let capture = capture.with_peer_cache(&client);
    let event = |id, user_id, edit: bool| {
        let mut raw = message(CHAT, id, "fixture");
        raw.from_id = Some(tl::types::PeerUser { user_id }.into());
        raw.edit_date = edit.then_some(1_700_000_001);
        frame(update(raw, CHAT, id, edit))
    };
    let rename = tl::types::UpdateUserName {
        user_id: 5,
        first_name: "Dispatcher".into(),
        last_name: String::new(),
        usernames: vec![],
    };
    capture
        .observe(
            &[
                event(1, 5, true),
                frame(rename.into()),
                event(2, 5, false),
                event(3, 6, true),
                event(4, 9_007_199_254_740_993, true),
            ],
            &[],
            &[],
            false,
        )
        .await
        .unwrap();
    let user = raw_tl_user(5, Some("Current"), None, None);
    capture
        .observe(&[event(5, 5, true)], &[user.into()], &[], false)
        .await
        .unwrap();
    let entries = serde_json::to_value(page(&journal, CHAT).await).unwrap();
    let entries = entries["entries"].as_array().unwrap();
    let authors = entries
        .iter()
        .map(|entry| &entry["change"]["author"])
        .collect::<Vec<_>>();
    assert_eq!(authors[0]["kind"], "bot");
    assert!(authors[0]["display_name"].is_null());
    assert_eq!(authors[1]["kind"], "bot");
    assert_eq!(authors[1]["display_name"], "Dispatcher");
    assert_eq!(authors[2]["kind"], "user");
    assert_eq!(authors[2]["display_name"], "");
    assert_eq!(authors[3]["kind"], "unknown");
    assert_eq!(authors[3]["user_id"], "9007199254740993");
    assert_eq!(authors[4]["kind"], "user");
    assert_eq!(authors[4]["display_name"], "Current");
    client.close().await;
}
