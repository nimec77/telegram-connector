use crate::identity_http::{Fixture, browser_config};
use crate::service::accounts::{ActiveAccount, Hosted};
use crate::service::build_router;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::sync::Arc;
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::metadata_fixture::MetadataFixture;
use telegram_core::telegram::client::stalled_client;
use telegram_core::test_helpers::raw_tl_channel;

#[tokio::test]
async fn owner_group_directory_is_origin_bound_charged_and_generation_scoped() {
    let mut fixture = Fixture::start().await;
    let root = tempfile::tempdir().expect("account root");
    let config = serde_json::from_value(json!({
        "data_root":root.path(), "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["browser-client"], "client_names":{"browser-client":"Web reader"}, "eligible_groups":["chat:42","supergroup:99"],
        "eligible_channels":["7"],
        "rate_limiting":{"max_tokens":8,"refill_rate":0.001}
    }))
    .expect("config");
    let hosted = Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("hosted service"));
    let verifier = fixture.read_verifier();
    let issuer = verifier.issuer().to_owned();
    let router = build_router(verifier, browser_config(), Some(hosted.clone())).expect("router");
    let (base, session) = fixture.sign_in_to(router).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("HTTP client");
    let endpoint = format!("{base}/v1/account/groups");
    let write = http
        .put(format!(
            "{base}/v1/account/group-send-grants/browser-client"
        ))
        .header(header::COOKIE, &session)
        .json(&json!({"generation":"foreign","expected_revision":0,"group_refs":[]}))
        .send()
        .await
        .expect("owner mutation without CSRF");
    assert_eq!(write.status(), StatusCode::FORBIDDEN);
    let owner_get = |query: &str| {
        http.get(format!("{endpoint}{query}"))
            .header(header::COOKIE, &session)
            .header("sec-fetch-site", "same-origin")
    };

    let foreign = hosted
        .store
        .start(&issuer, "other-user")
        .await
        .expect("other account");
    hosted
        .store
        .activate(&foreign, 2)
        .await
        .expect("link other");
    assert_eq!(
        owner_get("")
            .send()
            .await
            .expect("no owner account")
            .status(),
        StatusCode::NOT_FOUND
    );

    let generation = hosted
        .store
        .start(&issuer, "same-user")
        .await
        .expect("owner account");
    hosted
        .store
        .activate(&generation, 1)
        .await
        .expect("link owner");
    let (mut client, _runner, _session_root) = stalled_client().await;
    let mut group = raw_tl_channel(42, "Book club", None);
    group.broadcast = false;
    group.megagroup = true;
    let basic = grammers_client::tl::types::Chat {
        creator: false,
        left: false,
        deactivated: false,
        call_active: false,
        call_not_empty: false,
        noforwards: false,
        id: 42,
        title: "Small group".into(),
        photo: grammers_client::tl::enums::ChatPhoto::Empty,
        participants_count: 2,
        date: 1,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    };
    client.set_metadata_fixture(MetadataFixture {
        dialogs: vec![
            raw_tl_channel(7, "Broadcast", None).into(),
            basic.into(),
            group.into(),
        ],
        ..MetadataFixture::default()
    });
    let client = Arc::new(client);
    let mut account_limiter = None;
    hosted
        .seed_account(generation.clone(), |limiter| {
            limiter.refund(8);
            account_limiter = Some(limiter.clone());
            let (streams, _) = telegram_core::streams::test_support::account_streams(
                client.clone(),
                limiter.clone(),
                hosted.config.events.stream_limits(),
                hosted.streams.clone(),
            );
            let operations =
                AccountOperations::new(client.clone(), limiter, AccountLimits::default());
            ActiveAccount {
                client,
                streams,
                operations,
                capture: None,
            }
        })
        .await
        .expect("seed account");
    let limiter = account_limiter.expect("account limiter");
    for query in ["?limit=0", "?limit=101", "?offset=-1", "?unknown=true"] {
        assert_eq!(
            owner_get(query)
                .send()
                .await
                .expect("invalid query")
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        owner_get("")
            .header(header::ORIGIN, "https://elsewhere.example")
            .send()
            .await
            .expect("cross origin")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        owner_get("")
            .bearer_auth(fixture.read_token("same-user", false))
            .send()
            .await
            .expect("mixed credentials")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(limiter.available_tokens().floor(), 8.);

    for (offset, rows) in [
        (
            0,
            json!([{"group_ref":"chat:42","name":"Small group","eligible":true}]),
        ),
        (
            1,
            json!([{"group_ref":"supergroup:42","name":"Book club","eligible":false}]),
        ),
        (2, json!([])),
    ] {
        let result: Value = owner_get(&format!("?limit=1&offset={offset}"))
            .send()
            .await
            .expect("group listing")
            .error_for_status()
            .expect("owner response")
            .json()
            .await
            .expect("group page");
        assert_eq!(
            result,
            json!({"generation":generation.id(),"total":2,"groups":rows})
        );
    }
    assert_eq!(limiter.available_tokens().floor(), 5.);

    let channels: Value = http
        .get(format!("{base}/v1/account/channels"))
        .header(header::COOKIE, &session)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("channel listing")
        .error_for_status()
        .expect("owner response")
        .json()
        .await
        .expect("channel page");
    assert_eq!(channels["generation"], generation.id());
    assert_eq!(channels["total"], 2);
    assert_eq!(channels["channels"][0]["channel_id"], "7");
    assert_eq!(channels["channels"][0]["eligible"], true);
    assert_eq!(channels["channels"][1]["channel_id"], "42");
    assert_eq!(channels["channels"][1]["eligible"], false);
    assert_eq!(limiter.available_tokens().floor(), 4.);
    let conversations = |query: &str| {
        http.get(format!("{base}/v1/account/conversations{query}"))
            .header(header::COOKIE, &session)
            .header("sec-fetch-site", "same-origin")
    };
    for invalid in ["?limit=0".to_string(), format!("?q={}", "a".repeat(257))] {
        assert_eq!(
            conversations(&invalid)
                .send()
                .await
                .expect("bad search")
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        conversations("")
            .header(header::ORIGIN, "https://other.example")
            .send()
            .await
            .expect("cross-origin directory")
            .status(),
        StatusCode::FORBIDDEN
    );
    let page: Value = conversations("")
        .send()
        .await
        .expect("directory")
        .error_for_status()
        .expect("unified directory")
        .json()
        .await
        .expect("directory body");
    assert_eq!(page["generation"], generation.id());
    assert_eq!(page["total"], 3);
    assert_eq!(
        page["conversations"],
        json!([
            {"peer_ref":"channel:7","name":"Broadcast","history_eligible":true,"recording_eligible":false},
            {"peer_ref":"chat:42","name":"Small group","history_eligible":false,"recording_eligible":true},
            {"peer_ref":"supergroup:42","name":"Book club","history_eligible":false,"recording_eligible":false},
        ])
    );
    assert_eq!(
        page["clients"],
        json!([{"id":"browser-client","name":"Web reader"}])
    );
    let found: Value = conversations("?q=CLUB&limit=1")
        .send()
        .await
        .expect("search")
        .error_for_status()
        .expect("search success")
        .json()
        .await
        .expect("search result");
    assert_eq!(found["total"], 1);
    assert_eq!(found["conversations"][0], page["conversations"][2]);
    assert_eq!(limiter.available_tokens().floor(), 2.);
    assert!(
        hosted
            .store
            .recordings(&generation)
            .await
            .expect("selections")
            .groups
            .is_empty()
    );
}
