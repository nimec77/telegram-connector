use super::*;
use crate::contracts::groups::{Author, AuthorKind, Change, Page, ReplyKind};
use crate::contracts::{GrantUpdate, ReadGrant};
use crate::identity_http::{Fixture as Issuer, browser_config};
use crate::service::accounts::Hosted;
use crate::service::group_capture::fixture::{frame, message, update};
use crate::service::group_journal::PendingChange;
use crate::service::{AccountGeneration, build_router};
use grammers_client::tl;
use serde_json::{Value, json};
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiter;
use telegram_core::streams::{UpdateObserver, test_support};
use telegram_core::telegram::client::metadata_fixture::MetadataFixture;
use telegram_core::telegram::client::stalled_client;
use telegram_core::test_helpers::{raw_tl_channel, raw_tl_user};

#[path = "discovery_tests.rs"]
mod discovery_tests;

#[tokio::test]
async fn group_pages_replay_and_revocation_hides_the_pending_boundary() {
    let mut issuer = Issuer::start().await;
    let verifier = issuer.read_verifier();
    let issuer_url = verifier.issuer().to_owned();
    let root = tempfile::tempdir().expect("temporary hosted root");
    let config = serde_json::from_value(json!({
        "data_root":root.path(), "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["read-client","browser-client"],
        "eligible_groups":["chat:42","chat:43","supergroup:42"],
        "rate_limiting":{"max_tokens":40,"refill_rate":0.001}
    }))
    .expect("hosted config");
    let hosted = Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("hosted root"));
    let generation = hosted
        .store
        .start(verifier.issuer(), "same-user")
        .await
        .expect("account");
    hosted.store.activate(&generation, 1).await.expect("link");
    let update = |expected_revision| GrantUpdate {
        expected_revision,
        read: ReadGrant::None,
        send_enabled: false,
    };
    hosted
        .store
        .update_grant_with_groups(
            &generation,
            "read-client",
            update(0),
            Some(vec!["chat:42".into(), "supergroup:42".into()]),
        )
        .await
        .expect("grant");

    let (mut client, _runner, _session) = stalled_client().await;
    let mut supergroup = raw_tl_channel(42, "Fixture supergroup", None);
    supergroup.broadcast = false;
    supergroup.megagroup = true;
    let basic = basic_group(42);
    let restricted = tl::types::Chat {
        id: 44,
        ..basic.clone()
    };
    client.set_metadata_fixture(MetadataFixture {
        dialogs: vec![basic.into(), supergroup.into(), restricted.into()],
        ..MetadataFixture::default()
    });
    let client = Arc::new(client);
    let limiter = seed_fixture(&hosted, &generation, &client, None).await;

    let journal = hosted.groups.journal().expect("group journal");
    capture_edit_only_messages(&hosted, &generation, &client).await;
    let app = build_router(verifier, browser_config(), Some(Arc::clone(&hosted))).expect("routes");
    let (base, session) = issuer.sign_in_to(app).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("HTTP client");
    let token = issuer.read_token("same-user", false);
    let request = |group: &str, query: &str| {
        http.get(format!("{base}/v1/groups/{group}/changes?{query}"))
            .bearer_auth(&token)
    };
    let denied = request("chat:42", "start=earliest")
        .send()
        .await
        .expect("legacy journal");
    assert_eq!(
        denied.status(),
        StatusCode::NOT_FOUND,
        "operator eligibility and grant alone do not authorize replay"
    );
    let url = format!("{base}/v1/account/recordings");
    let bearer_owner = http
        .get(&url)
        .bearer_auth(&token)
        .header(header::ORIGIN, "https://service.example")
        .send()
        .await
        .expect("bearer at owner endpoint");
    assert_eq!(bearer_owner.status(), StatusCode::FORBIDDEN);
    let no_csrf = http
        .put(&url)
        .header(header::COOKIE, &session)
        .header(header::ORIGIN, "https://service.example")
        .json(&json!({"generation":generation.id(),"expected_revision":0,"group_refs":[]}))
        .send()
        .await
        .expect("no CSRF");
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let csrf = http
        .get(format!("{base}/v1/session"))
        .header(header::COOKIE, &session)
        .send()
        .await
        .expect("session")
        .json::<crate::contracts::SessionInfo>()
        .await
        .expect("owner")
        .csrf_token
        .unwrap();
    let snapshot = http
        .get(&url)
        .header(header::COOKIE, &session)
        .header(header::ORIGIN, "https://service.example")
        .send()
        .await
        .expect("get recordings")
        .json::<Value>()
        .await
        .expect("recording snapshot");
    assert_eq!(
        snapshot,
        json!({"generation":generation.id(), "revision":0, "group_refs":[]})
    );
    let put = |id: &str, revision: u64, groups: Value| {
        http.put(&url)
            .header(header::COOKIE, &session)
            .header(header::ORIGIN, "https://service.example")
            .header("x-csrf-token", &csrf)
            .json(&json!({"generation":id,"expected_revision":revision,"group_refs":groups}))
            .send()
    };
    for (groups, status) in [
        (json!(["chat:0042"]), StatusCode::BAD_REQUEST),
        (json!(vec!["chat:42"; 21]), StatusCode::BAD_REQUEST),
        (json!(["supergroup:43"]), StatusCode::NOT_FOUND),
        (json!(["chat:43"]), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            put(generation.id(), 0, groups)
                .await
                .expect("rejected selection")
                .status(),
            status
        );
    }
    let selected = put(generation.id(), 0, json!(["chat:42", "supergroup:42"]))
        .await
        .expect("select joined groups");
    assert_eq!(selected.status(), StatusCode::OK);
    assert_eq!(selected.json::<Value>().await.unwrap()["revision"], 1);
    let browser_page_query = |group: &str, query: &str| {
        http.get(format!("{base}/v1/account/groups/{group}/messages{query}"))
            .header(header::COOKIE, &session)
            .header(header::ORIGIN, "https://service.example")
    };
    let browser_page = |group: &str| browser_page_query(group, "");
    assert_eq!(
        browser_page("chat:42").send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "the adapter's explicit grant cannot authorize the browser"
    );
    hosted
        .store
        .update_grant_with_groups(
            &generation,
            "browser-client",
            update(0),
            Some(vec!["chat:42".into(), "supergroup:42".into()]),
        )
        .await
        .expect("grant browser access");
    let id_only = json!({
        "kind":"unknown", "user_id":"9007199254740993", "display_name":null, "username":null
    });
    let named = json!({
        "kind":"user", "user_id":"9007199254740993", "display_name":"Mina Ortiz", "username":"mina"
    });
    for (group, expected, author) in [
        ("chat:42", "Pickup in five minutes", &id_only),
        ("supergroup:42", "supergroup edit", &named),
    ] {
        let response = browser_page(group).send().await.expect("browser messages");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["x-telegram-read-version"]
                .to_str()
                .unwrap(),
            format!("{}:1", generation.id())
        );
        let page: Value = response.json().await.expect("recorded message page");
        assert_eq!(
            page["messages"],
            json!([{
                "message_id":"104", "text":expected, "posted_at":null,
                "edited_at":"2026-11-28T08:49:31Z", "author":author
            }])
        );
        assert!(page["recording_started_at"].is_string());
    }
    assert_eq!(
        browser_page("chat:42")
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
        "the browser route refuses adapter credentials"
    );
    assert_eq!(
        browser_page_query("chat:42", "?limit=0")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(generation.id(), 0, json!([])).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let response = request("chat:42", "start=earliest&limit=1")
        .send()
        .await
        .expect("chat response");
    assert_eq!(response.status(), StatusCode::OK);
    let basic: Page = response.json().await.expect("chat page");
    let response = request("supergroup:42", "start=earliest")
        .send()
        .await
        .expect("supergroup response");
    assert_eq!(response.status(), StatusCode::OK);
    let group: Page = response.json().await.expect("supergroup page");
    assert_ne!(group.stream_id, basic.stream_id);
    for (page, text, author) in [
        (&basic, "Pickup in five minutes", &id_only),
        (&group, "supergroup edit", &named),
    ] {
        assert_eq!(page.entries.len(), 1);
        assert_eq!(
            serde_json::to_value(&page.entries[0].change).unwrap(),
            json!({
                "type":"edited", "message_id":"104", "edited_at":"2026-11-28T08:49:31Z",
                "text":text, "author":author
            })
        );
    }
    let returned: Value = request("chat:42", &format!("after={}", basic.base_cursor))
        .send()
        .await
        .expect("replay")
        .json()
        .await
        .expect("JSON replay");
    assert_eq!(
        returned,
        serde_json::to_value(&basic).expect("same committed page")
    );
    let crossed = request("chat:42", &format!("after={}", group.base_cursor))
        .send()
        .await
        .expect("crossed cursor");
    assert_eq!(crossed.status(), StatusCode::BAD_REQUEST);
    let cursor = &basic.entries[0].cursor;
    let empty = request("chat:42", &format!("after={cursor}&wait_ms=20"))
        .send()
        .await
        .expect("empty wait");
    assert_eq!(empty.status(), StatusCode::OK);
    let empty: Page = empty.json().await.expect("empty page");
    assert_eq!(empty.base_cursor, *cursor);
    assert!(empty.entries.is_empty() && !empty.has_more);
    let bad = request("chat:42", "start=earliest&wait_ms=15001")
        .send()
        .await
        .expect("invalid wait");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let before = limiter.available_tokens();
    let pending = tokio::spawn(request("chat:42", &format!("after={cursor}&wait_ms=15000")).send());
    wait_for_membership(&limiter, before).await;
    let legacy_edit = json!({
        "type":"edited", "message_id":"104", "edited_at":"2026-11-28T08:50:01Z",
        "text":"second basic edit"
    });
    journal
        .append(
            generation.id(),
            "chat:42",
            vec![PendingChange {
                source: Some("second-edit-104".into()),
                change: serde_json::from_value(legacy_edit.clone())
                    .expect("pre-attribution journal format"),
            }],
        )
        .await
        .expect("commit change while waiting");
    hosted.groups.changed.notify_waiters();
    let response = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .expect("commit woke the poll")
        .expect("poll task")
        .expect("poll response");
    assert_eq!(response.status(), StatusCode::OK);
    let published: Value = response.json().await.expect("committed page");
    assert_eq!(published["entries"][0]["change"], legacy_edit);
    let published: Page = serde_json::from_value(published).unwrap();
    assert_eq!(published.base_cursor, *cursor);
    assert_eq!(published.entries.len(), 1);
    assert_eq!(published.entries[0].seq, "2");

    let cursor = &published.entries[0].cursor;
    let before = limiter.available_tokens();
    let stopped = tokio::spawn(request("chat:42", &format!("after={cursor}&wait_ms=15000")).send());
    wait_for_membership(&limiter, before).await;
    let stopped_settings = put(generation.id(), 1, json!(["supergroup:42"]))
        .await
        .expect("stop one group");
    assert_eq!(stopped_settings.status(), StatusCode::OK);
    assert_eq!(
        browser_page("chat:42").send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "the browser loses access when recording stops"
    );
    let response = tokio::time::timeout(Duration::from_secs(2), stopped)
        .await
        .expect("recording stop woke pending request")
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        request("supergroup:42", "start=earliest")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        put(generation.id(), 2, json!(["chat:42", "supergroup:42"]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let before = limiter.available_tokens();
    let pending = tokio::spawn(request("chat:42", &format!("after={cursor}&wait_ms=15000")).send());
    wait_for_membership(&limiter, before).await;
    {
        let _transition = hosted.transition.lock().await;
        hosted
            .store
            .update_grant_with_groups(&generation, "browser-client", update(1), Some(Vec::new()))
            .await
            .expect("revoke browser grant");
        hosted
            .store
            .update_grant_with_groups(&generation, "read-client", update(1), Some(Vec::new()))
            .await
            .expect("revoke while waiting");
        let _ = hosted.grant_changes.send(());
    }
    assert_eq!(
        browser_page("chat:42").send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "the open browser session loses its revoked read grant"
    );
    let response = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .expect("revocation woke the poll")
        .expect("poll task")
        .expect("revocation response");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let error: Value = response.json().await.expect("safe error");
    assert_eq!(error, json!({"error":{"code":"unavailable_resource"}}));
    let retired = hosted
        .store
        .retire(&issuer_url, "same-user", 1)
        .await
        .expect("unlink")
        .expect("retired account");
    assert!(retired == generation);
    journal
        .retire(generation.id())
        .await
        .expect("purge retired stream");
    let replacement = hosted
        .store
        .start(&issuer_url, "same-user")
        .await
        .expect("relink");
    hosted
        .store
        .activate(&replacement, 1)
        .await
        .expect("activate replacement");
    hosted
        .store
        .update_grant_with_groups(
            &replacement,
            "read-client",
            update(0),
            Some(vec!["chat:42".into()]),
        )
        .await
        .expect("grant to replacement link");
    seed_fixture(&hosted, &replacement, &client, None).await;
    journal
        .enable(replacement.id(), "chat:42", 1)
        .await
        .expect("replacement stream");
    assert_eq!(
        put(generation.id(), 0, json!([])).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        request("chat:42", "start=earliest")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        put(replacement.id(), 0, json!(["chat:42"]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let expired = request("chat:42", &format!("after={cursor}"))
        .send()
        .await
        .expect("expired cursor response");
    assert_eq!(expired.status(), StatusCode::GONE);
    let expired: Value = expired.json().await.expect("recovery boundary");
    assert_eq!(expired["error"]["code"], "cursor_expired");
    assert_eq!(expired["base_seq"], "0");
    assert_ne!(expired["stream_id"], basic.stream_id);

    // Choices retained from an earlier deployment can include a group the account
    // has since left and another that the new operator policy excludes.
    let mut settings = hosted.store.recordings(&replacement).await.unwrap();
    let start = settings.groups["chat:42"];
    settings.revision += 1;
    settings.groups.insert("chat:43".into(), start);
    settings.groups.insert("chat:44".into(), start);
    hosted
        .store
        .save_recordings(&replacement, 1, &settings)
        .await
        .unwrap();
    hosted
        .store
        .update_grant_with_groups(
            &replacement,
            "browser-client",
            update(0),
            Some(vec!["chat:42".into(), "chat:43".into(), "chat:44".into()]),
        )
        .await
        .unwrap();
    let waiting = browser_page("chat:42").send().await.unwrap();
    assert_eq!(waiting.status(), StatusCode::OK);
    let waiting: Value = waiting.json().await.unwrap();
    assert_eq!(waiting["messages"], json!([]));
    assert_eq!(waiting["has_changes"], false);
    assert!(waiting["recording_started_at"].is_string());
    for group in ["chat:43", "chat:44"] {
        let denied = browser_page(group).send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::NOT_FOUND, "{group}");
        assert_eq!(
            denied.json::<Value>().await.unwrap(),
            json!({"error":{"code":"unavailable_resource"}})
        );
    }
    let original = PendingChange {
        source: Some("added:101".into()),
        change: Change::Added {
            message_id: "101".into(),
            posted_at: "2026-11-21T10:03:01Z".into(),
            author: Author {
                kind: AuthorKind::User,
                user_id: Some("52".into()),
                display_name: Some("Sam".into()),
                username: None,
            },
            text: "Original text".into(),
            reply_kind: ReplyKind::None,
            reply_to_message_id: None,
        },
    };
    let edits = ["101", "102"].map(|id| PendingChange {
        source: Some(format!("edit-{id}")),
        change: Change::Edited {
            message_id: id.into(),
            edited_at: "2026-11-21T10:04:01Z".into(),
            text: format!("Text for {id}"),
            author: None,
        },
    });
    journal
        .append(
            replacement.id(),
            "chat:42",
            std::iter::once(original).chain(edits).collect(),
        )
        .await
        .unwrap();
    let first = browser_page_query("chat:42", "?limit=1")
        .send()
        .await
        .unwrap();
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["messages"][0]["text"], "Text for 102");
    assert_eq!(first["messages"][0]["author"], Value::Null);
    let before = format!("?before={}", first["next_cursor"].as_str().unwrap());
    let second = browser_page_query("chat:42", &before).send().await.unwrap();
    let second: Value = second.json().await.unwrap();
    assert_eq!(second["messages"][0]["text"], "Text for 101");
    assert_eq!(
        second["messages"][0]["author"],
        json!({
            "kind":"user","user_id":"52","display_name":"Sam","username":null
        })
    );
    assert_eq!(
        put(replacement.id(), 2, json!([])).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        put(replacement.id(), 3, json!(["chat:42"]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let expired = browser_page_query("chat:42", &before).send().await.unwrap();
    assert_eq!(expired.status(), StatusCode::GONE);
    assert_eq!(
        expired.json::<Value>().await.unwrap(),
        json!({"error":{"code":"cursor_expired"}})
    );

    hosted.cancellation.cancel();
}

async fn capture_edit_only_messages(
    hosted: &Hosted,
    generation: &AccountGeneration,
    client: &Arc<TelegramClient>,
) {
    let basic = GroupRef::Chat(42);
    let supergroup = GroupRef::Supergroup(42);
    let start = RecordingStart {
        epoch: 1,
        pts: 0,
        started_at: None,
    };
    let capture = Capture::new(
        Arc::clone(hosted.groups.journal().unwrap()),
        generation.id().to_owned(),
        [(basic, start), (supergroup, start)].into(),
        [basic, supergroup].into(),
        Arc::clone(&hosted.groups.changed),
        hosted.groups.pending_gap(generation.id()).unwrap(),
    )
    .with_peer_cache(client);
    capture.started().await.expect("start fixture capture");
    let user_id = 9_007_199_254_740_993;
    let profile = raw_tl_user(user_id, Some("Mina"), Some("Ortiz"), Some("mina")).into();
    for (group, text, users) in [
        (basic, "Pickup in five minutes", &[][..]),
        (
            supergroup,
            "supergroup edit",
            std::slice::from_ref(&profile),
        ),
    ] {
        let mut raw = message(group, 104, text);
        raw.from_id = Some(tl::types::PeerUser { user_id }.into());
        raw.edit_date = Some(1_795_855_771);
        capture
            .observe(&[frame(update(raw, group, 1, true))], users, &[], false)
            .await
            .expect("capture Telegram edit");
    }
}

async fn wait_for_membership(limiter: &RateLimiter, before: f64) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while limiter.available_tokens() >= before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("long poll authorized and checking membership");
}

async fn seed_fixture(
    hosted: &Hosted,
    generation: &AccountGeneration,
    client: &Arc<TelegramClient>,
    capture: Option<Arc<Capture>>,
) -> Arc<RateLimiter> {
    let mut account_limiter = None;
    hosted
        .seed_account(generation.clone(), |limiter| {
            limiter.refund(40);
            account_limiter = Some(Arc::clone(&limiter));
            let (streams, _) = test_support::account_streams(
                client.clone(),
                limiter.clone(),
                hosted.config.events.stream_limits(),
                Arc::clone(&hosted.streams),
            );
            let operations =
                AccountOperations::new(Arc::clone(client), limiter, AccountLimits::default());
            ActiveAccount {
                client: Arc::clone(client),
                operations,
                streams,
                capture,
            }
        })
        .await
        .expect("fixture account");
    account_limiter.expect("fixture limiter")
}

fn basic_group(id: i64) -> tl::types::Chat {
    tl::types::Chat {
        creator: false,
        left: false,
        deactivated: false,
        call_active: false,
        call_not_empty: false,
        noforwards: false,
        id,
        title: "Fixture chat".into(),
        photo: tl::types::ChatPhotoEmpty {}.into(),
        participants_count: 2,
        date: 1,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    }
}
