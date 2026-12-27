use super::*;
use crate::contracts::{GrantUpdate, ReadGrant};
use crate::identity::Audience;
use crate::identity_http::{Fixture, browser_config};
use crate::service::accounts::ActiveAccount;
use crate::service::{HostedConfig, build_router};
use reqwest::{StatusCode, header};
use secrecy::SecretString;
use serde_json::{Value, json};
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::telegram::client::metadata_fixture::MetadataFixture;
use telegram_core::telegram::client::stalled_client;
use telegram_core::test_helpers::raw_tl_channel;

fn replacement(
    generation: &AccountGeneration,
    expected_revision: u64,
    refs: &[&str],
) -> ReplaceGroupSendGrant {
    ReplaceGroupSendGrant {
        generation: generation.id().to_owned(),
        expected_revision,
        group_refs: refs.iter().map(|s| s.to_string()).collect(),
    }
}

#[tokio::test]
async fn group_send_grants_survive_restart_but_not_relink() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open(root.path()).await.expect("fresh store");
    let first = store.start("issuer", "owner").await.expect("first link");
    store.activate(&first, 101).await.expect("activate");
    store
        .update_grant(
            &first,
            "writer",
            GrantUpdate {
                expected_revision: 0,
                read: ReadGrant::AllJoined,
                send_enabled: true,
            },
        )
        .await
        .expect("legacy grant");
    let (empty, id) = store
        .load_group_send_grant(&first, "writer")
        .await
        .expect("fresh grant");
    assert_eq!(empty.revision, 0);
    assert_eq!(id, Some(101));
    assert!(empty.group_refs.is_empty());
    let change = || {
        store.replace_group_send_grant(&first, "writer", replacement(&first, 0, &["supergroup:42"]))
    };
    let changes = tokio::join!(change(), change());
    assert!(matches!(
        changes,
        (Ok(_), Err(StorageError::Conflict)) | (Err(StorageError::Conflict), Ok(_))
    ));
    drop(store);
    let store = AccountStore::open(root.path()).await.expect("restart");
    let (grant, id) = store
        .load_group_send_grant(&first, "writer")
        .await
        .expect("restored grant");
    assert_eq!(id, Some(101));
    assert_eq!(grant.group_refs, ["supergroup:42"]);
    assert_eq!(grant.revision, 1);
    store.retire("issuer", "owner", 10).await.expect("retire");
    let second = store
        .start("issuer", "owner")
        .await
        .expect("replacement link");
    store.activate(&second, 102).await.expect("new user");
    assert!(matches!(
        store.load_group_send_grant(&first, "writer").await,
        Err(StorageError::Missing)
    ));
    let (empty, id) = store
        .load_group_send_grant(&second, "writer")
        .await
        .expect("new grant");
    assert_eq!(id, Some(102));
    assert!(empty.group_refs.is_empty());
    assert_eq!(empty.revision, 0);
    let empty = store
        .replace_group_send_grant(&second, "writer", replacement(&second, 0, &[]))
        .await
        .expect("new revocation");
    assert_eq!(empty.revision, 1);
    assert!(matches!(
        store
            .replace_group_send_grant(
                &second,
                "writer",
                replacement(&first, 1, &["supergroup:42"])
            )
            .await,
        Err(StorageError::Conflict)
    ));
}

#[tokio::test]
async fn group_send_cross_owner_denied() {
    let mut fixture = Fixture::start().await;
    let root = tempfile::tempdir().expect("private root");
    let mut config: HostedConfig = serde_json::from_value(json!({
        "data_root":root.path(), "telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["browser-client","writer","paused"], "client_names":{"writer":"Taxi"},
        "eligible_groups":["supergroup:42","supergroup:7"], "sending_enabled":true,
        "group_text_clients":{"writer":["supergroup:42","supergroup:7","supergroup:9"],"paused":[]}
    }))
    .expect("config");
    config.set_group_send_key(SecretString::from("a".repeat(32)));
    let hosted = Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("hosted service"));
    let verifier = fixture.read_verifier();
    let issuer = verifier.issuer().to_owned();
    let router =
        build_router(verifier, browser_config(), Some(Arc::clone(&hosted))).expect("router");
    let (base, cookie) = fixture.sign_in_to(router).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("loopback");
    let get = |path: &str| {
        http.get(format!("{base}/v1/{path}"))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-origin")
            .send()
    };
    let session = get("session").await.unwrap().json::<Value>().await.unwrap();
    let path = "account/group-send-grants/writer";
    let put = |generation: &AccountGeneration, revision: u64, groups: &[&str]| {
        http.put(format!("{base}/v1/{path}"))
        .header(header::COOKIE,&cookie)
        .header(header::ORIGIN,"https://service.example")
        .header("x-csrf-token",session["csrf_token"].as_str().unwrap())
        .json(&json!({"generation":generation.id(),"expected_revision":revision,"group_refs":groups})).send()
    };
    let token = fixture.direct_token(Audience::Api, "writer", "telegram.group_send");
    let context = || {
        http.get(format!("{base}/v1/group-sends/context"))
            .bearer_auth(&token)
            .send()
    };

    let foreign = hosted.store.start(&issuer, "another").await.unwrap();
    hosted.store.activate(&foreign, 202).await.unwrap();
    hosted
        .store
        .replace_group_send_grant(
            &foreign,
            "writer",
            replacement(&foreign, 0, &["supergroup:42"]),
        )
        .await
        .unwrap();
    assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(context().await.unwrap().status(), StatusCode::NOT_FOUND);

    let own = hosted.store.start(&issuer, "same-user").await.unwrap();
    hosted.store.activate(&own, 101).await.unwrap();
    assert_eq!(
        get("account").await.unwrap().json::<Value>().await.unwrap()["group_send_clients"],
        json!([{"id":"paused","group_refs":[]},{"id":"writer","name":"Taxi","group_refs":["supergroup:42","supergroup:7"]}])
    );
    assert_eq!(
        get(path).await.unwrap().json::<Value>().await.unwrap(),
        json!({"generation":own.id(),"revision":0,"group_refs":[]})
    );
    let positional = http
        .put(format!("{base}/v1/{path}"))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://service.example")
        .header("x-csrf-token", session["csrf_token"].as_str().unwrap())
        .json(&json!([own.id(), 0, []]))
        .send()
        .await
        .unwrap();
    assert_eq!(positional.status(), StatusCode::BAD_REQUEST);
    assert_eq!(context().await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(
        put(&foreign, 0, &[]).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        put(&own, 0, &["supergroup:9"]).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    for invalid in [
        vec!["chat:42"],
        vec!["supergroup:042"],
        vec!["supergroup:42", "supergroup:42"],
    ] {
        assert_eq!(
            put(&own, 0, &invalid).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    let (mut client, _runner, _session_root) = stalled_client().await;
    let mut group = raw_tl_channel(42, "Joined", None);
    group.broadcast = false;
    group.megagroup = true;
    client.set_metadata_fixture(MetadataFixture {
        dialogs: vec![raw_tl_channel(7, "Broadcast", None).into(), group.into()],
        ..MetadataFixture::default()
    });
    let client = Arc::new(client);
    hosted
        .seed_account(own.clone(), |limiter| {
            limiter.refund(4);
            let (streams, _) = telegram_core::streams::test_support::account_streams(
                client.clone(),
                limiter.clone(),
                hosted.config.events.stream_limits(),
                Arc::clone(&hosted.streams),
            );
            let operations =
                AccountOperations::new(Arc::clone(&client), limiter, AccountLimits::default());
            ActiveAccount {
                client,
                streams,
                operations,
                capture: None,
            }
        })
        .await
        .expect("seed");
    assert_eq!(
        get("account/conversations")
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["clients"],
        json!([{"id":"browser-client"}])
    );
    assert_eq!(
        put(&own, 0, &["supergroup:7"]).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        put(&own, 0, &["supergroup:42"])
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!({"generation":own.id(),"revision":1,"group_refs":["supergroup:42"]})
    );
    assert_eq!(
        put(&own, 0, &[]).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let result = context().await.unwrap();
    assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        result.json::<Value>().await.unwrap(),
        json!({"generation":own.id(),"revision":1,"group_refs":["supergroup:42"],"telegram_user_id":"101"})
    );

    hosted
        .store
        .replace_group_send_grant(
            &own,
            "writer",
            replacement(&own, 1, &["supergroup:42", "supergroup:9"]),
        )
        .await
        .unwrap();
    assert_eq!(
        context().await.unwrap().json::<Value>().await.unwrap()["group_refs"],
        json!(["supergroup:42"])
    );
    hosted
        .store
        .db
        .lock()
        .await
        .execute(
            "UPDATE generations SET telegram_id=NULL WHERE id=?1",
            [own.id()],
        )
        .await
        .unwrap();
    assert_eq!(context().await.unwrap().status(), StatusCode::NOT_FOUND);
    let revoke = put(&own, 2, &[])
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        revoke,
        json!({"generation":own.id(),"revision":3,"group_refs":[]})
    );
    assert_eq!(
        hosted.store.grant(&own, "writer").await.unwrap().revision,
        0
    );
    assert_eq!(hosted.store.recordings(&own).await.unwrap().revision, 0);
    assert_eq!(
        hosted
            .store
            .load_group_send_grant(&foreign, "writer")
            .await
            .unwrap()
            .0
            .revision,
        1
    );
}
