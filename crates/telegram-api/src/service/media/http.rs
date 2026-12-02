use crate::contracts::{GrantUpdate, MAX_ORIGINAL_FILE_BYTES, ReadGrant};
use crate::identity_http::Fixture as Issuer;
use crate::service::accounts::{ActiveAccount, Hosted};
use crate::service::{BrowserConfig, build_router};
use axum::http::header;
use reqwest::StatusCode;
use secrecy::SecretString;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use telegram_core::error::Error;
use telegram_core::operations::{AccountLimits, AccountOperations, JoinedMediaSource};
use telegram_core::rate_limiter::{RateLimiter, RateLimiterTrait as _};
use telegram_core::telegram::types::{
    ChannelId, MediaBatch, MediaDownload, MediaFetchOutcome, MediaType, OriginalMediaFile,
    PeerNamespace,
};
use tokio::net::TcpListener;

#[derive(Default)]
struct JoinedImages {
    left: AtomicBool,
    checks: AtomicUsize,
    downloads: AtomicUsize,
}

#[async_trait::async_trait]
impl JoinedMediaSource for JoinedImages {
    async fn verify_media_channel(&self, channel: ChannelId) -> Result<(), Error> {
        self.checks.fetch_add(1, Ordering::Relaxed);
        if self.left.load(Ordering::Acquire) || channel != ChannelId::new(42).unwrap() {
            return Err(Error::ChannelNotFound(channel.to_string()));
        }
        Ok(())
    }

    async fn joined_file(
        &self,
        channel: ChannelId,
        message_id: i32,
        max_bytes: u64,
    ) -> Result<OriginalMediaFile, Error> {
        self.verify_media_channel(channel).await?;
        assert_eq!(max_bytes, MAX_ORIGINAL_FILE_BYTES as u64);
        let bytes = match message_id {
            104 => b"OggS\x00\xff".to_vec(),
            105 => return Err(Error::NoDownloadableMedia),
            106 => vec![0; MAX_ORIGINAL_FILE_BYTES + 1],
            _ => panic!("unexpected fixture message"),
        };
        Ok(OriginalMediaFile {
            channel_id: channel,
            peer_namespace: PeerNamespace::Channel,
            media_type: MediaType::Audio,
            mime_type: "audio/ogg".into(),
            file_name: Some("track.ogg".into()),
            bytes,
            lease: None,
        })
    }

    async fn joined_media(
        &self,
        channel: ChannelId,
        ids: &[i32],
        _: u32,
    ) -> Result<MediaBatch, Error> {
        self.verify_media_channel(channel).await?;
        self.downloads.fetch_add(1, Ordering::Relaxed);
        assert_eq!(ids, [104, 105]);
        let outcomes = ids
            .iter()
            .map(|&message_id| {
                let bytes = if message_id == 104 {
                    telegram_core::test_helpers::create_test_jpeg(80, 30)
                } else {
                    b"unreadable fixture".to_vec()
                };
                MediaFetchOutcome {
                    message_id,
                    result: Ok(MediaDownload {
                        lease: None,
                        channel_id: channel,
                        peer_namespace: PeerNamespace::Channel,
                        source_size_bytes: bytes.len() as u64,
                        bytes,
                        media_type: MediaType::Photo,
                        is_thumbnail: false,
                        caption: None,
                        width: None,
                        height: None,
                        video_info: None,
                        largest_width: None,
                        largest_height: None,
                    }),
                }
            })
            .collect();
        Ok(MediaBatch {
            channel_id: channel,
            peer_namespace: PeerNamespace::Channel,
            outcomes,
            deadline: None,
            stream: None,
        })
    }
}

struct MediaHttp {
    hosted: Arc<Hosted>,
    images: Arc<JoinedImages>,
    limiter: Arc<RateLimiter>,
    base: String,
    http: reqwest::Client,
    token: String,
    server: tokio::task::JoinHandle<()>,
    _issuer: Issuer,
    _root: tempfile::TempDir,
    _session: tempfile::TempDir,
}

impl Drop for MediaHttp {
    fn drop(&mut self) {
        self.hosted.cancellation.cancel();
        self.server.abort();
    }
}

async fn start() -> (MediaHttp, impl Send) {
    let issuer = Issuer::start().await;
    let verifier = issuer.read_verifier();
    let root = tempfile::tempdir().expect("data root");
    let config = serde_json::from_value(json!({
        "data_root": root.path(), "telegram": {"api_id":1,"api_hash":"fixture"},
        "registered_clients":["read-client"], "eligible_channels":["42"],
        "rate_limiting": {"max_tokens":10, "refill_rate":0.001, "media_download_cost":3}
    }))
    .expect("config");
    let hosted = Hosted::open(config)
        .await
        .unwrap_or_else(|_| panic!("open hosted root"));
    let generation = hosted
        .store
        .start(verifier.issuer(), "listener")
        .await
        .expect("generation");
    hosted
        .store
        .activate(&generation, 17)
        .await
        .expect("activate");
    hosted
        .store
        .update_grant(
            &generation,
            "read-client",
            GrantUpdate {
                expected_revision: 0,
                read: ReadGrant::Channels(vec!["42".into()]),
                send_enabled: false,
            },
        )
        .await
        .expect("grant");
    let (mut client, _runner, _session) = telegram_core::telegram::client::stalled_client().await;
    let images = Arc::new(JoinedImages::default());
    client.set_media_source(images.clone());
    let client = Arc::new(client);
    let mut account_limiter = None;
    hosted
        .seed_account(generation, |limiter| {
            limiter.refund(10);
            account_limiter = Some(limiter.clone());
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
                capture: None,
                operations,
            }
        })
        .await
        .expect("seed leased account");
    let limiter = account_limiter.expect("limiter");
    let app = build_router(
        verifier,
        BrowserConfig {
            client_id: "browser".into(),
            client_secret: SecretString::from("test secret"),
            callback_url: url::Url::parse("https://service.example/auth/callback")
                .expect("callback"),
        },
        Some(Arc::clone(&hosted)),
    )
    .expect("router");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .expect("client");
    let token = issuer.read_token("listener", false);
    (
        MediaHttp {
            hosted,
            images,
            limiter,
            base,
            http,
            token,
            server,
            _issuer: issuer,
            _root: root,
            _session,
        },
        _runner,
    )
}

#[tokio::test]
async fn media_http_renders_charges_and_rechecks_membership_before_serving_cached_jpeg() {
    let (fixture, _runner) = start().await;
    let MediaHttp {
        hosted,
        images,
        limiter,
        base,
        http,
        token,
        ..
    } = &fixture;
    let response = http
        .post(format!("{base}/v1/media/previews"))
        .bearer_auth(token)
        .json(&json!({"channel_id":"42","message_ids":[104,105,104],"max_dimension":64}))
        .send()
        .await
        .expect("preview")
        .error_for_status()
        .expect("authorized");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let body: Value = response.json().await.expect("items");
    let items = body["items"].as_array().expect("ordered items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["message_id"], 104);
    assert_eq!(items[0]["width"], 64);
    assert_eq!(items[0]["height"], 24);
    assert_eq!(items[0]["mime_type"], "image/jpeg");
    assert_eq!(
        items[1],
        json!({"message_id":105,"error":{"code":"download_failed"}})
    );
    assert_eq!(limiter.available_tokens().floor(), 7.0);
    let handle = items[0]["handle"].as_str().expect("opaque handle");
    let wrong_route = http
        .get(format!("{base}/v1/media/files/{handle}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_route.status(), StatusCode::NOT_FOUND);
    let get = || {
        http.get(format!("{base}/v1/media/{handle}"))
            .bearer_auth(token)
    };
    let response = get()
        .send()
        .await
        .expect("download")
        .error_for_status()
        .expect("joined");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let jpeg = response.bytes().await.expect("image body");
    assert_eq!(items[0]["size_bytes"], jpeg.len());
    assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9]));
    images.left.store(true, Ordering::Release);
    let response = get().send().await.expect("membership removed");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.json::<Value>().await.expect("safe error"),
        json!({"error":{"code":"unavailable_resource"}})
    );
    images.left.store(false, Ordering::Release);
    hosted
        .media
        .state
        .lock()
        .unwrap()
        .objects
        .get_mut(handle)
        .unwrap()
        .expires_at = tokio::time::Instant::now();
    let response = get().send().await.expect("expired handle");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(limiter.available_tokens().floor(), 5.0);
    assert_eq!(images.checks.load(Ordering::Relaxed), 3);
    assert_eq!(images.downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn originals_return_caller_bound_handles_and_serve_exact_typed_attachments() {
    let (fixture, _runner) = start().await;
    let MediaHttp {
        hosted,
        images,
        limiter,
        base,
        http,
        token,
        ..
    } = &fixture;
    let create = |id: u32| {
        http.post(format!("{base}/v1/media/files"))
            .bearer_auth(token)
            .json(&json!({"channel_id":"42","message_id":id}))
    };
    for invalid_id in [0, u32::MAX] {
        assert_eq!(
            create(invalid_id).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(limiter.available_tokens().floor(), 10.0);
    let response = create(104)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let metadata: Value = response.json().await.unwrap();
    let handle = metadata["handle"].as_str().unwrap();
    assert_eq!(
        metadata,
        json!({
            "channel_id":"42", "message_id":104, "handle":handle, "media_type":"audio",
            "mime_type":"audio/ogg", "file_name":"track.ogg", "size_bytes":6
        })
    );
    assert_eq!(limiter.available_tokens().floor(), 7.0);
    let get = || {
        http.get(format!("{base}/v1/media/files/{handle}"))
            .bearer_auth(token)
    };
    let wrong_route = http
        .get(format!("{base}/v1/media/{handle}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_route.status(), StatusCode::NOT_FOUND);
    let body = get().send().await.unwrap().error_for_status().unwrap();
    assert_eq!(body.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(body.headers()[header::CONTENT_TYPE], "audio/ogg");
    assert_eq!(body.headers()[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(body.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(body.bytes().await.unwrap().as_ref(), b"OggS\x00\xff");
    images.left.store(true, Ordering::Release);
    assert_eq!(get().send().await.unwrap().status(), StatusCode::NOT_FOUND);
    images.left.store(false, Ordering::Release);
    hosted
        .media
        .state
        .lock()
        .unwrap()
        .objects
        .get_mut(handle)
        .unwrap()
        .expires_at = tokio::time::Instant::now();
    assert_eq!(get().send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(limiter.available_tokens().floor(), 5.0);
}

#[tokio::test]
async fn file_creation_reports_missing_attachments_and_refuses_oversized_source_bytes() {
    let (fixture, _runner) = start().await;
    let MediaHttp {
        hosted,
        base,
        http,
        token,
        ..
    } = &fixture;
    for (id, status, code) in [
        (105, StatusCode::BAD_REQUEST, "no_downloadable_media"),
        (106, StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
    ] {
        let response = http
            .post(format!("{base}/v1/media/files"))
            .bearer_auth(token)
            .json(&json!({"channel_id":"42","message_id":id}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error":{"code":code}})
        );
    }
    assert!(hosted.media.state.lock().unwrap().objects.is_empty());
}
