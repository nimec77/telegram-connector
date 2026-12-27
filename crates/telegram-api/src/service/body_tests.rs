use super::*;
use crate::identity_http::Fixture as Issuer;
use axum::body::Bytes;
use futures::StreamExt as _;
use serde_json::json;
use std::time::Duration;
use tokio::net::TcpListener;

#[tokio::test]
async fn stalled_json_body_releases_handler_admission() {
    assert_stalled_body_times_out("/v1/messages/batch", 1, 4).await;
}

#[tokio::test]
async fn original_file_download_deadline_includes_the_stalled_request_body() {
    assert_stalled_body_times_out("/v1/media/files", 4, 1).await;
}

async fn assert_stalled_body_times_out(path: &str, request_seconds: u64, download_secs: u64) {
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().expect("data root");
    let config = serde_json::from_value(json!({
        "data_root":root.path(),
        "telegram":{"api_id":1,"api_hash":"fixture","timeouts":{"download_secs":download_secs}},
        "registered_clients":["read-client"], "request_seconds":request_seconds, "max_in_flight":1
    }))
    .expect("hosted settings");
    let (app, shutdown) = hosted_router(
        issuer.read_verifier(),
        BrowserConfig {
            client_id: "browser".into(),
            client_secret: SecretString::from("fixture secret"),
            callback_url: url::Url::parse("https://service.example/auth/callback")
                .expect("callback"),
        },
        config,
    )
    .await
    .expect("hosted app");
    let socket = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", socket.local_addr().expect("address"));
    let server = tokio::spawn(async move {
        axum::serve(socket, app).await.expect("serve");
    });
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .expect("client");
    let chunks = futures::stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"{")) })
        .chain(futures::stream::pending());
    let started = tokio::time::Instant::now();
    let response = http
        .post(format!("{base}{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(reqwest::Body::wrap_stream(chunks))
        .send()
        .await
        .expect("timeout reply");
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout took {:?}",
        started.elapsed()
    );
    let response = http
        .get(format!("{base}/v1/session"))
        .send()
        .await
        .expect("next request");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    shutdown.cancel();
    server.abort();
}

#[tokio::test]
async fn admission_429_reports_http_wait_without_telegram_or_request_data() {
    use super::group_changes::GroupMonitoring;
    use super::group_journal::GroupJournal;
    use super::group_journal::timing::Reporter;
    let issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let config: HostedConfig = serde_json::from_value(json!({
        "data_root":root.path(),"telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["reader"],"eligible_groups":[]
    }))
    .unwrap();
    let mut journal = GroupJournal::open(root.path(), config.group_changes.retention())
        .await
        .unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    journal.timing = Some(Reporter::new(tx));
    let hosted = accounts::Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("fixture"));
    let mut hosted = Arc::try_unwrap(hosted).unwrap_or_else(|_| panic!("exclusive fixture"));
    hosted.groups = GroupMonitoring::new(Some(journal), None);
    let verifier = issuer.read_verifier();
    let state = Arc::new(ServiceState {
        auth: Authentication::Oidc {
            browser: Box::new(
                BrowserAuth::new(crate::identity_http::browser_config(), &verifier).unwrap(),
            ),
            verifier,
        },
        admission: Semaphore::new(0),
        bearer_challenge: HeaderValue::from_static("Bearer"),
        hosted: Some(Arc::new(hosted)),
    });
    let app = Router::new()
        .route(
            "/v1/groups/{group}/changes",
            get(|| async { StatusCode::NO_CONTENT }),
        )
        .layer(middleware::from_fn_with_state(Arc::clone(&state), admit))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            private_response,
        ));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/groups/private-group/changes?after=secret",
        socket.local_addr().unwrap()
    );
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let denied = http
        .get(&url)
        .bearer_auth("sensitive-credential")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(denied.headers()[header::RETRY_AFTER], "1");
    assert_eq!(
        rx.try_recv().expect("HTTP wait sample").timing_json(),
        json!({
            "event":"hosted_http_429","http_429":1,"retry_after_seconds":1,"dropped_telemetry":0
        })
    );
    state.admission.add_permits(1);
    assert_eq!(
        http.get(&url).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert!(rx.try_recv().is_err());
    server.abort();
}
