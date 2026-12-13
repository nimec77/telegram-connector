use super::*;
use grammers_client::session::types::PeerId;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use telegram_core::telegram::client::client_fixture::{AvatarSource, avatar_jpeg, avatar_user};

#[derive(Default)]
struct Photos {
    current: AtomicI64,
    downloads: AtomicUsize,
    stalled: Notify,
    pause_profile: AtomicBool,
    resume_profile: Notify,
}

#[async_trait::async_trait]
impl AvatarSource for Photos {
    async fn users(
        &self,
        group: PeerId,
        message_id: i32,
        user_id: i64,
    ) -> Result<Vec<tl::enums::User>, Error> {
        assert!(matches!(message_id, 1..=3));
        if self.pause_profile.load(Ordering::Relaxed) {
            self.stalled.notify_one();
            self.resume_profile.notified().await;
        }
        if self.current.load(Ordering::Relaxed) == -1 {
            return Err(Error::RateLimit {
                retry_after_seconds: 45,
                detail: String::new(),
            });
        }
        let id = match user_id {
            5 if Some(group) == PeerId::chat(41) => self.current.load(Ordering::Relaxed),
            6 if Some(group) == PeerId::channel(41) => 888,
            7 => 999,
            8 | 9 if Some(group) == PeerId::channel(41) => {
                let tl::enums::User::User(mut user) = avatar_user(user_id, 888, false) else {
                    panic!("full fixture profile");
                };
                if user_id == 8 {
                    user.photo = None;
                } else if let Some(tl::enums::UserProfilePhoto::Photo(photo)) = &mut user.photo {
                    photo.personal = true;
                }
                return Ok(vec![user.into()]);
            }
            _ => panic!("wrong group or sender"),
        };
        Ok(vec![avatar_user(user_id, id, false)])
    }

    async fn small_photo(&self, user_id: i64, _: i64) -> Result<Vec<u8>, Error> {
        self.downloads.fetch_add(1, Ordering::Relaxed);
        if user_id == 7 {
            self.stalled.notify_one();
            return std::future::pending().await;
        }
        Ok(avatar_jpeg())
    }
}

async fn record_author(
    capture: &Capture,
    group: GroupRef,
    message_id: i32,
    user_id: i64,
    photo_id: i64,
) {
    let mut raw = message(group, message_id, "private text");
    raw.from_id = Some(tl::types::PeerUser { user_id }.into());
    capture
        .observe(
            &[frame(update(raw, group, 100 + message_id, false))],
            &[avatar_user(user_id, photo_id, false)],
            &[],
            false,
        )
        .await
        .unwrap();
}

async fn seed_photos(
    hosted: &Arc<Hosted>,
    generation: &AccountGeneration,
) -> (Arc<Capture>, Arc<Photos>) {
    let (mut client, _runner, _session) = stalled_client().await;
    client.set_metadata_fixture(dialogs());
    let photos = Arc::new(Photos::default());
    photos.current.store(777, Ordering::Relaxed);
    client.set_avatar_source(photos.clone());
    let (limiter, capture) = seed_client(hosted, generation, client).await;
    limiter.refund(100);
    (capture, photos)
}

async fn setup(
    issuer: &mut Issuer,
    hosted: &Arc<Hosted>,
) -> (Owner, AccountGeneration, Arc<Capture>, Arc<Photos>) {
    let generation = link(hosted, issuer).await;
    let (capture, photos) = seed_photos(hosted, &generation).await;
    let owner = Owner::sign_in(issuer, hosted).await;
    let groups = ["chat:41", "supergroup:41"];
    owner.select(&generation, 0, &groups).await;
    for client in ["read-client", "second-client"] {
        owner.grant(&generation, 0, client, &groups).await;
    }
    capture.started().await.unwrap();
    record_author(&capture, GroupRef::Chat(41), 1, 5, 777).await;
    record_author(&capture, GroupRef::Chat(41), 2, 5, 777).await;
    record_author(&capture, GroupRef::Supergroup(41), 1, 6, 888).await;
    (owner, generation, capture, photos)
}

#[tokio::test]
async fn legacy_avatars_after_v3_restore_wait_for_capture_and_recheck_the_new_message() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, generation, capture, _) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let original = owner.snapshot(&token).await;
    drop(capture);
    stop(hosted, owner, &mut issuer).await;
    {
        // Reproduce a fully restored v3 journal without a pending upgrade marker.
        let db = libsql::Builder::new_local(root.path().join("group-journal.db"))
            .build()
            .await
            .unwrap()
            .connect()
            .unwrap();
        db.execute_transactional_batch(concat!(
            "DROP TABLE group_recording_periods; DROP TABLE group_period_restore;",
            include_str!("../group_journal/periods.sql"),
            "INSERT INTO group_recording_periods(stream_id, epoch, start_seq, awaiting_capture)
             SELECT id, 1, NULL, 0 FROM group_streams;"
        ))
        .await
        .expect("restored v3 periods");
    }
    let hosted = enabled(root.path()).await;
    let (capture, _) = seed_photos(&hosted, &generation).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let before = owner.snapshot(&token).await;
    let row = &before["groups"][0];
    assert_eq!(
        row["recording_period_id"],
        original["groups"][0]["recording_period_id"]
    );
    assert_eq!(row["replay_start"], json!({"state":"unknown"}));
    capture.started().await.unwrap();
    // The initial membership probe missed this group. Its first confirmed
    // update activates capture and carries the new addition in the same batch.
    let group = GroupRef::Chat(41);
    capture
        .observe(
            &[frame(update(message(group, 3, "new"), group, 103, false))],
            &[avatar_user(5, 777, false)],
            &[basic_group(41).into()],
            false,
        )
        .await
        .unwrap();
    let page = owner.batch(&token, "chat:41", &["2", "3"]).await;
    let rows = &page["results"];
    assert_eq!(rows[0], json!({"message_id":"2", "status":"unavailable"}));
    assert_eq!(rows[1]["status"], "available");
    assert_eq!(rows[1]["author_id"], "5");
    let handle = rows[1]["handle"].as_str().unwrap();
    let get = || owner.photo("chat:41", handle).bearer_auth(&token).send();
    let response = get().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    let jpeg = response.bytes().await.unwrap();
    assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.len() <= 32768);
    assert_eq!(owner.snapshot(&token).await, before);

    let deletion = tl::types::UpdateDeleteMessages {
        messages: vec![3],
        pts: 104,
        pts_count: 1,
    };
    capture
        .observe(&[frame(deletion.into())], &[], &[], false)
        .await
        .unwrap();
    assert_eq!(get().await.unwrap().status(), StatusCode::NOT_FOUND);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_reject_absent_and_personal_photos_even_with_retained_evidence() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, generation, capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    record_author(&capture, GroupRef::Supergroup(41), 2, 8, 888).await;
    record_author(&capture, GroupRef::Supergroup(41), 3, 9, 888).await;
    let authors = hosted
        .groups
        .journal()
        .unwrap()
        .avatar_authors(generation.id(), "supergroup:41", 1, &[1, 2, 3])
        .await
        .unwrap();
    assert_eq!(authors.len(), 3);
    let page = owner.batch(&token, "supergroup:41", &["1", "2", "3"]).await;
    let rows = &page["results"];
    assert_eq!(rows[0]["author_id"], "6");
    assert_eq!(rows[1], json!({"message_id":"2", "status":"unavailable"}));
    assert_eq!(rows[2], json!({"message_id":"3", "status":"unavailable"}));
    assert_eq!(photos.downloads.load(Ordering::Relaxed), 1);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_reserve_for_recordings_selected_while_a_probe_is_pending() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, generation, _capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let lease = hosted
        .recording_lease(&generation)
        .unwrap_or_else(|_| panic!("recording lease"));
    let limiter = lease.limiter();
    limiter.refund(100);
    limiter.acquire(94).await.unwrap();
    photos.pause_profile.store(true, Ordering::Relaxed);
    let request = owner.batch(&token, "chat:41", &["1"]);
    tokio::pin!(request);
    tokio::select! {
        _ = photos.stalled.notified() => (),
        _ = &mut request => panic!("expected a pending profile probe"),
    }
    owner
        .select(&generation, 1, &["chat:41", "supergroup:41", "chat:42"])
        .await;
    photos.resume_profile.notify_one();
    assert_eq!(request.await["results"][0]["status"], "unavailable");
    assert!(limiter.available_tokens() >= 3.0);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_preserve_membership_budget_for_the_capture_sweep() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, generation, capture, _) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let lease = hosted
        .recording_lease(&generation)
        .unwrap_or_else(|_| panic!("recording lease"));
    let limiter = lease.limiter();
    let before = capture.membership_losses().await;
    limiter.refund(100);
    limiter.acquire(96).await.unwrap();
    // Two selected groups need two tokens. Metadata fits, the download does not.
    let page = owner.batch(&token, "chat:41", &["1"]).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    capture
        .refresh_memberships(async {
            hosted
                .groups
                .memberships(
                    &lease.client().client,
                    limiter,
                    capture.selected().await,
                    Duration::from_secs(1),
                )
                .await
        })
        .await
        .unwrap();
    assert_eq!(capture.membership_losses().await, before);
    assert_eq!(page["results"][0]["status"], "unavailable");
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_never_share_a_ticket_across_conflicting_sender_types() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _, capture, _) = setup(&mut issuer, &hosted).await;
    let group = GroupRef::Chat(41);
    capture
        .observe(
            &[frame(update(message(group, 3, "bot"), group, 103, false))],
            &[avatar_user(5, 777, true)],
            &[],
            false,
        )
        .await
        .unwrap();
    capture
        .observe(&[], &[avatar_user(5, 777, false)], &[], false)
        .await
        .unwrap();
    let token = issuer.read_token("same-user", false);
    let page = owner.batch(&token, "chat:41", &["1", "3"]).await;
    assert_eq!(page["results"][0]["status"], "available");
    assert_eq!(
        page["results"][1],
        json!({"message_id":"3","status":"unavailable"})
    );
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_stop_new_photo_requests_during_a_telegram_flood_wait() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _, _capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    photos.current.store(-1, Ordering::Relaxed);
    let failed = owner.batch(&token, "chat:41", &["1"]).await;
    assert_eq!(failed["results"][0]["status"], "unavailable");
    photos.current.store(777, Ordering::Relaxed);
    let blocked = owner.batch(&token, "supergroup:41", &["1"]).await;
    assert_eq!(blocked["results"][0]["status"], "unavailable");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(46)).await;
    tokio::time::resume();
    let recovered = owner.batch(&token, "supergroup:41", &["1"]).await;
    assert_eq!(recovered["results"][0]["status"], "available");
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_expire_with_the_issuing_credential_even_for_a_fresh_bearer() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _, _capture, _) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let page = owner.batch(&token, "chat:41", &["1"]).await;
    let handle = page["results"][0]["handle"].as_str().unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    let response = owner
        .photo("chat:41", handle)
        .bearer_auth(issuer.read_token("same-user", false))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_bind_repeated_senders_to_group_client_and_current_photo() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _generation, capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let other = issuer.direct_token(Audience::Api, "second-client", "telegram.read");
    let page = owner.batch(&token, "chat:41", &["1", "9", "2"]).await;
    let rows = &page["results"];
    assert_eq!(rows[0]["status"], "available");
    assert_eq!(rows[0]["author_id"], "5");
    assert_eq!(rows[0]["message_id"], "1");
    assert_eq!(rows[1], json!({"message_id":"9", "status":"unavailable"}));
    assert_eq!(rows[2]["message_id"], "2");
    assert_eq!(rows[2]["handle"], rows[0]["handle"]);
    assert_eq!(rows[2]["version"], rows[0]["version"]);
    assert_eq!(photos.downloads.load(Ordering::Relaxed), 1);
    let handle = rows[0]["handle"].as_str().unwrap();
    assert_eq!(handle.len(), 32);
    let now = crate::identity::unix_now().unwrap();
    assert!((now + 1..=now + 120).contains(&rows[0]["expires_at_unix"].as_u64().unwrap()));
    let second = owner.batch(&token, "supergroup:41", &["1"]).await;
    assert_eq!(second["results"][0]["author_id"], "6");
    let get = |group: &str, token: &str| owner.photo(group, handle).bearer_auth(token).send();
    assert_eq!(
        get("supergroup:41", &token).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get("chat:41", &other).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let response = get("chat:41", &token).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    let jpeg = response.bytes().await.unwrap();
    assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.len() <= 32768);
    assert_eq!(photos.downloads.load(Ordering::Relaxed), 2);

    let peer_page = owner.batch(&other, "chat:41", &["1"]).await;
    let peer_handle = peer_page["results"][0]["handle"].as_str().unwrap();
    photos.current.store(778, Ordering::Relaxed);
    assert_eq!(
        get("chat:41", &token).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    photos.current.store(777, Ordering::Relaxed);
    assert_eq!(
        owner
            .photo("chat:41", peer_handle)
            .bearer_auth(&other)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get("chat:41", &token).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    photos.current.store(778, Ordering::Relaxed);
    capture
        .observe(&[], &[avatar_user(5, 778, false)], &[], false)
        .await
        .unwrap();
    let fresh = owner.batch(&token, "chat:41", &["1"]).await;
    assert_eq!(fresh["results"][0]["status"], "available");
    assert_ne!(fresh["results"][0]["version"], rows[0]["version"]);
    let fresh_handle = fresh["results"][0]["handle"].as_str().unwrap();
    capture
        .observe(
            &[],
            &[raw_tl_user(5, Some("No photo"), None, None).into()],
            &[],
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        owner
            .photo("chat:41", fresh_handle)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_do_not_survive_regrants_or_a_restarted_recording() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, generation, _capture, _) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let page = owner.batch(&token, "chat:41", &["1"]).await;
    let handle = page["results"][0]["handle"].as_str().unwrap();
    let get = |handle: &str| owner.photo("chat:41", handle).bearer_auth(&token).send();
    owner.grant(&generation, 1, "read-client", &[]).await;
    assert_eq!(get(handle).await.unwrap().status(), StatusCode::NOT_FOUND);
    owner
        .grant(&generation, 2, "read-client", &["chat:41"])
        .await;
    assert_eq!(get(handle).await.unwrap().status(), StatusCode::NOT_FOUND);
    let page = owner.batch(&token, "chat:41", &["2"]).await;
    let handle = page["results"][0]["handle"].as_str().unwrap();
    owner.select(&generation, 1, &[]).await;
    owner.select(&generation, 2, &["chat:41"]).await;
    assert_eq!(get(handle).await.unwrap().status(), StatusCode::NOT_FOUND);
    let old = owner.batch(&token, "chat:41", &["2"]).await;
    assert_eq!(old["results"][0]["status"], "unavailable");
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_unlink_stops_a_pending_batch_and_invalidates_issued_bytes() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _, capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let page = owner.batch(&token, "chat:41", &["1"]).await;
    let handle = page["results"][0]["handle"].as_str().unwrap();
    record_author(&capture, GroupRef::Chat(41), 3, 7, 999).await;
    let pending = owner
        .avatars("chat:41")
        .bearer_auth(&token)
        .json(&json!({"message_ids":["1","3"]}))
        .send();
    tokio::pin!(pending);
    tokio::select! {
        _ = photos.stalled.notified() => (),
        _ = &mut pending => panic!("expected a pending photo lookup"),
    }
    owner
        .owner_headers(owner.http.delete(format!("{}/v1/account/link", owner.base)))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let response = pending.await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(!response.text().await.unwrap().contains("handle"));
    let response = owner
        .photo("chat:41", handle)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_timeout_per_author_without_blocking_capture_and_cache_the_miss() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let (owner, _, capture, photos) = setup(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    record_author(&capture, GroupRef::Chat(41), 3, 7, 999).await;
    let request = owner.batch(&token, "chat:41", &["3", "1"]);
    tokio::pin!(request);
    tokio::select! {
        _ = photos.stalled.notified() => (),
        _ = &mut request => panic!("expected an in-flight download"),
    }
    tokio::time::timeout(
        Duration::from_millis(500),
        record(&capture, GroupRef::Chat(41), 4, "new"),
    )
    .await
    .unwrap();
    let page = request.await;
    assert_eq!(
        page["results"][0],
        json!({"status":"unavailable","message_id":"3"})
    );
    assert_eq!(page["results"][1]["status"], "available");
    let retry = owner.batch(&token, "chat:41", &["3"]).await;
    assert_eq!(retry["results"][0]["status"], "unavailable");
    assert_eq!(photos.downloads.load(Ordering::Relaxed), 2);
    hosted.cancellation.cancel();
}

impl Owner {
    async fn batch(&self, token: &str, group: &str, ids: &[&str]) -> Value {
        let response = self
            .avatars(group)
            .bearer_auth(token)
            .json(&json!({"message_ids":ids}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        response.json().await.unwrap()
    }
    fn avatars(&self, group: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/v1/groups/{group}/author-avatars", self.base))
    }

    fn photo(&self, group: &str, handle: &str) -> reqwest::RequestBuilder {
        self.http.get(format!(
            "{}/v1/groups/{group}/author-avatars/{handle}",
            self.base
        ))
    }
}

#[tokio::test]
async fn avatars_require_opt_in_and_direct_read_on_both_routes() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    link(&hosted, &issuer).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let post = || owner.avatars("chat:41").json(&json!({"message_ids":["1"]}));
    let get = || owner.photo("chat:41", "a".repeat(32).as_str());
    for request in [post(), get()] {
        let response = request
            .bearer_auth(issuer.read_token("same-user", false))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for request in [owner.owner_headers(post()), owner.owner_headers(get())] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let token = issuer.read_token("same-user", false);
    assert_eq!(owner.snapshot(&token).await, json!({"groups":[]}));
    hosted.cancellation.cancel();
}

async fn enabled(root: &std::path::Path) -> Arc<Hosted> {
    let config = serde_json::from_value(json!({
        "data_root":root,"telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["browser-client","read-client","second-client"],
        "author_avatar_clients":["read-client","second-client"],
        "rate_limiting":{"max_tokens":100,"refill_rate":0.001,"media_download_cost":1}
    }))
    .expect("opt-in configuration");
    Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|_| panic!("hosted configuration"))
}

#[tokio::test]
async fn avatars_keep_unresolved_items_in_order_and_leave_replay_intact() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (limiter, capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    owner
        .grant(&generation, 0, "read-client", &["chat:41"])
        .await;
    let unselected = owner
        .avatars("chat:41")
        .bearer_auth(&token)
        .json(&json!({"message_ids":["1"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unselected.status(), StatusCode::NOT_FOUND);
    owner.select(&generation, 0, &["chat:41"]).await;
    capture.started().await.unwrap();
    record(&capture, GroupRef::Chat(41), 1, "stay private").await;
    let snapshot = owner.snapshot(&token).await;
    let before = owner.page(&token, &snapshot["groups"][0]).await;
    let tokens = limiter.available_tokens();
    assert_eq!(
        owner.batch(&token, "chat:41", &["2147483647", "1"]).await,
        json!({"results":[{"message_id":"2147483647","status":"unavailable"},{"message_id":"1","status":"unavailable"}]})
    );
    assert!((0.9..=1.0).contains(&(tokens - limiter.available_tokens())));
    assert_eq!(before, owner.page(&token, &snapshot["groups"][0]).await);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn avatars_reject_untrusted_keys_before_membership_or_download() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = enabled(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (limiter, _capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let before = limiter.available_tokens();
    for body in [
        json!([["1"]]),
        json!({"message_ids":[]}),
        json!({"message_ids":["1","1"]}),
        json!({"message_ids":[1]}),
        json!({"message_ids":["0"]}),
        json!({"message_ids":["01"]}),
        json!({"message_ids":["+1"]}),
        json!({"message_ids":["2147483648"]}),
        json!({"message_ids":["1"], "user_id":"42"}),
        json!({"message_ids":["1"], "username":"private"}),
        json!({"message_ids":["1"], "url":"https://example.org"}),
        json!({"message_ids":(1..=21).map(|id| id.to_string()).collect::<Vec<_>>()}),
    ] {
        let response = owner
            .avatars("chat:41")
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
    }
    let valid = || owner.avatars("chat:41").json(&json!({"message_ids":["1"]}));
    assert_eq!(
        valid().bearer_auth(&token).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    for unauthorized in [
        issuer.read_token("same-user", true),
        issuer.send_token("same-user", "read-client"),
    ] {
        for request in [valid(), owner.photo("chat:41", "unknown")] {
            assert_eq!(
                request
                    .bearer_auth(&unauthorized)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    assert!(limiter.available_tokens() >= before);
    hosted.cancellation.cancel();
}
