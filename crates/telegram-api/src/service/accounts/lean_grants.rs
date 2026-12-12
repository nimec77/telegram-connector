use crate::contracts::{GrantUpdate, ReadGrant, SessionInfo};
use crate::identity_http::{Fixture, browser_config};
use crate::service::accounts::{ActiveAccount, Hosted};
use crate::service::{AccountGeneration, build_router};
use reqwest::{Client, header};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashSet;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use telegram_core::operations::{AccountLimits, AccountOperations};
use telegram_core::rate_limiter::RateLimiterTrait as _;
use telegram_core::streams::test_support;
use telegram_core::telegram::client::metadata_fixture::MetadataFixture;
use telegram_core::telegram::client::stalled_client;
use telegram_core::test_helpers::raw_tl_channel;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    ceiling: Option<Vec<String>>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Step {
    current_generation: bool,
    expected_revision: u64,
    request: ReadGrant,
    status: u16,
    stored: ReadGrant,
    revision: u64,
    direct: Vec<String>,
    delegated: Vec<String>,
}

#[tokio::test]
#[ignore = "requires the Lean executable built by just verify-conformance"]
async fn lean_grant_conformance() {
    let output = Command::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../verification/.lake/build/bin/grant_cases"
    ))
    .output()
    .expect("build grant_cases with just verify-conformance");
    assert!(
        output.status.success(),
        "grant_cases exited {}",
        output.status
    );
    let traces: [Trace; 5] = serde_json::from_slice(&output.stdout).expect("five Lean traces");
    let ceilings: HashSet<_> = traces.iter().map(|t| t.ceiling.as_deref()).collect();
    assert_eq!(ceilings.len(), traces.len(), "duplicate Lean ceiling");
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("loopback client");
    for trace in traces {
        assert!(
            !trace.steps.is_empty(),
            "empty Lean trace for {:?}",
            trace.ceiling
        );
        replay(&http, trace).await;
    }
}

async fn replay(http: &Client, trace: Trace) {
    let root = tempfile::tempdir().expect("disposable account storage");
    let mut issuer = Fixture::start().await;
    let verifier = issuer.read_verifier();
    let mut config = json!({
        "data_root": root.path(), "telegram": {"api_id": 1, "api_hash": "fixture"},
        "registered_clients": ["read-client", "browser-client"],
        "rate_limiting": {"max_tokens": 64}
    });
    if let Some(ids) = &trace.ceiling {
        config["eligible_channels"] = json!(ids);
    }
    let hosted = Hosted::open_config(
        serde_json::from_value(config).expect("hosted config"),
        false,
    )
    .await
    .unwrap_or_else(|_| panic!("hosted service"));
    let generation = hosted
        .store
        .start(verifier.issuer(), "same-user")
        .await
        .expect("generation");
    hosted
        .store
        .activate(&generation, 1)
        .await
        .expect("activate");
    // A grant can predate the current deployment ceiling.
    hosted
        .store
        .update_grant(
            &generation,
            "read-client",
            GrantUpdate {
                expected_revision: 0,
                read: ReadGrant::Channels(vec!["10".into(), "2".into()]),
                send_enabled: false,
            },
        )
        .await
        .expect("legacy grant");
    let _session_dir = seed_channels(&hosted, generation.clone()).await;
    let app = build_router(verifier, browser_config(), Some(Arc::clone(&hosted))).expect("routes");
    let (base, cookie) = issuer.sign_in_to(app).await;
    let info: SessionInfo = http
        .get(format!("{base}/v1/session"))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .expect("owner session")
        .error_for_status()
        .expect("signed in")
        .json()
        .await
        .expect("session info");
    let csrf = info.csrf_token.expect("owner CSRF token");
    let direct = issuer.read_token("same-user", false);
    let delegated = issuer.read_token("same-user", true);
    for (index, step) in trace.steps.into_iter().enumerate() {
        let context = format!(
            "ceiling {:?}, step {index}, request {:?}",
            trace.ceiling, step.request
        );
        let id = if step.current_generation {
            generation.id()
        } else {
            "stale"
        };
        let reply = http
            .put(format!("{base}/v1/account/grants/read-client"))
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, "https://service.example")
            .header("x-csrf-token", &csrf)
            .json(&json!({
                "generation": id, "expected_revision": step.expected_revision,
                "read": step.request, "send_enabled": false
            }))
            .send()
            .await
            .expect("owner edit");
        assert_eq!(reply.status().as_u16(), step.status, "{context}");
        let stored = hosted
            .store
            .grant(&generation, "read-client")
            .await
            .expect("persisted grant");
        assert_eq!(stored.revision, step.revision, "{context}");
        assert_eq!(stored.read, step.stored, "{context}");
        assert_eq!(
            visible(http, &base, &direct).await,
            step.direct,
            "direct, {context}"
        );
        assert_eq!(
            visible(http, &base, &delegated).await,
            step.delegated,
            "delegated, {context}"
        );
    }
    issuer.stop_api().await;
}

async fn seed_channels(hosted: &Hosted, generation: AccountGeneration) -> tempfile::TempDir {
    let (mut client, _sender, session) = stalled_client().await;
    client.set_metadata_fixture(MetadataFixture {
        dialogs: vec![
            raw_tl_channel(2, "Two", None).into(),
            raw_tl_channel(10, "Ten", None).into(),
        ],
        ..MetadataFixture::default()
    });
    let client = Arc::new(client);
    hosted
        .seed_account(generation, |limiter| {
            limiter.refund(64);
            let (streams, _) = test_support::account_streams(
                client.clone(),
                limiter.clone(),
                hosted.config.events.stream_limits(),
                Arc::clone(&hosted.streams),
            );
            let operations =
                AccountOperations::new(Arc::clone(&client), limiter, AccountLimits::default());
            ActiveAccount {
                client,
                operations,
                streams,
                capture: None,
            }
        })
        .await
        .expect("seed account");
    session
}

async fn visible(http: &Client, base: &str, bearer: &str) -> Vec<String> {
    let page: serde_json::Value = http
        .get(format!("{base}/v1/channels"))
        .bearer_auth(bearer)
        .send()
        .await
        .expect("list channels")
        .error_for_status()
        .expect("authorized listing")
        .json()
        .await
        .expect("channel page");
    let mut ids: Vec<String> = page["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .map(|row| row["channel_id"].as_str().expect("channel ID").to_owned())
        .collect();
    assert_eq!(page["total"], ids.len(), "total includes hidden channels");
    ids.sort_unstable();
    ids
}
