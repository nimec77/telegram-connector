use super::*;
use crate::contracts::SessionInfo;
use crate::identity::Audience;
use telegram_core::telegram::client::metadata_fixture::GroupProbeGate;

#[path = "avatar_tests.rs"]
mod avatar_tests;

struct Owner {
    http: reqwest::Client,
    base: String,
    cookie: String,
    csrf: String,
}

impl Owner {
    async fn sign_in(issuer: &mut Issuer, hosted: &Arc<Hosted>) -> Self {
        let app = build_router(
            issuer.read_verifier(),
            browser_config(),
            Some(Arc::clone(hosted)),
        )
        .expect("hosted routes");
        let (base, cookie) = issuer.sign_in_to(app).await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let csrf = http
            .get(format!("{base}/v1/session"))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .json::<SessionInfo>()
            .await
            .unwrap()
            .csrf_token
            .expect("owner CSRF");
        Self {
            http,
            base,
            cookie,
            csrf,
        }
    }

    fn discover(&self, token: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/v1/groups/recordings", self.base))
            .bearer_auth(token)
    }

    fn discover_with_titles(&self, token: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/v1/groups/recordings?include=title", self.base))
            .bearer_auth(token)
    }

    async fn snapshot(&self, token: &str) -> Value {
        let response = self.discover(token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    fn owner_headers(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, "https://service.example")
            .header("x-csrf-token", &self.csrf)
    }

    async fn save(&self, path: &str, body: &Value) {
        self.owner_headers(self.http.put(format!("{}/v1/account/{path}", self.base)))
            .json(body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .expect("owner save");
    }

    async fn select(&self, generation: &AccountGeneration, revision: u64, groups: &[&str]) {
        self.save(
            "recordings",
            &json!({
                "generation":generation.id(), "expected_revision":revision, "group_refs":groups
            }),
        )
        .await;
    }

    async fn grant(
        &self,
        generation: &AccountGeneration,
        revision: u64,
        client: &str,
        groups: &[&str],
    ) {
        self.save(
            &format!("grants/{client}"),
            &json!({
                "generation":generation.id(), "expected_revision":revision, "group_refs":groups,
                "read":{"kind":"all_joined"}, "send_enabled":false
            }),
        )
        .await;
    }

    async fn changes(&self, token: &str, entry: &Value) -> reqwest::Response {
        let group = entry["group_ref"].as_str().unwrap();
        let cursor = entry["replay_start"]["base_cursor"].as_str().unwrap();
        self.http
            .get(format!(
                "{}/v1/groups/{group}/changes?after={cursor}",
                self.base
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    async fn page(&self, token: &str, entry: &Value) -> Value {
        self.changes(token, entry)
            .await
            .error_for_status()
            .expect("replay")
            .json()
            .await
            .unwrap()
    }

    async fn selection(&self) -> Value {
        self.owner_headers(
            self.http
                .get(format!("{}/v1/account/recordings", self.base)),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
    }
}

async fn open(root: &std::path::Path) -> Arc<Hosted> {
    open_with_limits(
        root,
        &["chat:41", "chat:42", "supergroup:41", "supergroup:42"],
        100,
        0.001,
        30,
    )
    .await
}

async fn open_with_limits(
    root: &std::path::Path,
    allowed: &[&str],
    capacity: u32,
    refill: f64,
    request_seconds: u64,
) -> Arc<Hosted> {
    let config = serde_json::from_value(json!({
        "data_root":root,"telegram":{"api_id":1,"api_hash":"fixture"},
        "registered_clients":["browser-client","read-client","second-client"],
        "eligible_groups":allowed, "request_seconds":request_seconds,
        "rate_limiting":{"max_tokens":capacity,"refill_rate":refill,"media_download_cost":1,"transcription_cost":1},
        "group_changes":{"retention_bytes":262144}
    }))
    .unwrap();
    Hosted::open_config(config, false)
        .await
        .unwrap_or_else(|e| panic!("hosted config: {:?}", e.0))
}

async fn link(hosted: &Hosted, issuer: &Issuer) -> AccountGeneration {
    let generation = hosted
        .store
        .start(issuer.read_verifier().issuer(), "same-user")
        .await
        .unwrap();
    hosted.store.activate(&generation, 1).await.unwrap();
    generation
}

fn supergroup(id: i64) -> tl::types::Channel {
    let mut group = raw_tl_channel(id, "Joined supergroup", None);
    group.broadcast = false;
    group.megagroup = true;
    group
}

fn dialogs() -> MetadataFixture {
    MetadataFixture {
        dialogs: vec![
            basic_group(41).into(),
            basic_group(42).into(),
            supergroup(41).into(),
            supergroup(42).into(),
        ],
        ..MetadataFixture::default()
    }
}

async fn seed(
    hosted: &Hosted,
    generation: &AccountGeneration,
    observations: MetadataFixture,
) -> (Arc<RateLimiter>, Arc<Capture>) {
    let (mut client, _runner, _session) = stalled_client().await;
    client.set_metadata_fixture(observations);
    seed_client(hosted, generation, client).await
}

async fn seed_client(
    hosted: &Hosted,
    generation: &AccountGeneration,
    client: TelegramClient,
) -> (Arc<RateLimiter>, Arc<Capture>) {
    let client = Arc::new(client);
    let selected = hosted
        .store
        .recordings(generation)
        .await
        .unwrap()
        .selected(&hosted.groups)
        .unwrap();
    let capture = Arc::new(
        Capture::new(
            Arc::clone(hosted.groups.journal().unwrap()),
            generation.id().into(),
            selected,
            HashSet::new(),
            Arc::clone(&hosted.groups.changed),
            hosted.groups.pending_gap(generation.id()).unwrap(),
        )
        .with_peer_cache(&client)
        .with_author_avatars(!hosted.config.author_avatar_clients.is_empty()),
    );
    hosted.groups.register(generation.id(), &capture).unwrap();
    let limiter = seed_fixture(hosted, generation, &client, Some(Arc::clone(&capture))).await;
    (limiter, capture)
}

fn refs(snapshot: &Value) -> Vec<&str> {
    snapshot["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["group_ref"].as_str().unwrap())
        .collect()
}

async fn record(capture: &Capture, group: GroupRef, id: i32, text: &str) {
    capture
        .observe(
            &[frame(update(
                message(group, id, text),
                group,
                100 + id,
                false,
            ))],
            &[],
            &[],
            false,
        )
        .await
        .expect("journal update");
}

async fn stop(hosted: Arc<Hosted>, owner: Owner, issuer: &mut Issuer) {
    drop(owner);
    issuer.stop_api().await;
    hosted.begin_draining();
    hosted.wait_drained().await;
}

async fn pending_snapshot(
    owner: &Owner,
    token: &str,
    gate: &GroupProbeGate,
) -> tokio::task::JoinHandle<Result<reqwest::Response, reqwest::Error>> {
    gate.arm();
    let pending = tokio::spawn(owner.discover_with_titles(token).send());
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
        .await
        .expect("discovery reached membership check");
    pending
}

#[tokio::test]
async fn discovery_requires_a_direct_read_bearer() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    link(&hosted, &issuer).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    assert_eq!(owner.snapshot(&token).await, json!({"groups":[]}));
    let url = format!("{}/v1/groups/recordings", owner.base);
    for request in [
        owner.http.get(&url),
        owner.owner_headers(owner.http.get(&url)),
        owner.discover(&issuer.read_token("same-user", true)),
        owner.discover_with_titles(&issuer.read_token("same-user", true)),
        owner.discover(&issuer.send_token("same-user", "read-client")),
        owner.discover(&issuer.direct_token(Audience::Mcp, "read-client", "telegram.read")),
        owner.discover(&issuer.direct_token(Audience::Api, "unknown-client", "telegram.read")),
    ] {
        let response = request.send().await.unwrap();
        assert!(
            matches!(
                response.status(),
                StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
            ),
            "{}",
            response.status()
        );
    }
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_includes_joined_group_titles_only_for_readable_recordings_on_request() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let mut basic = basic_group(41);
    basic.title = "  Такси 🚕  ".into();
    let mut blank = basic_group(42);
    blank.title = " \t ".into();
    let mut large = supergroup(41);
    large.title = "🚕".repeat(260);
    let observations = MetadataFixture {
        dialogs: vec![
            basic.into(),
            blank.into(),
            large.into(),
            supergroup(42).into(),
        ],
        ..MetadataFixture::default()
    };
    let (_, _capture) = seed(&hosted, &generation, observations).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let allowed = ["chat:41", "chat:42", "supergroup:41"];
    owner
        .select(
            &generation,
            0,
            &["chat:41", "chat:42", "supergroup:41", "supergroup:42"],
        )
        .await;
    owner.grant(&generation, 0, "read-client", &allowed).await;

    let legacy = owner.snapshot(&token).await;
    assert_eq!(refs(&legacy), allowed);
    assert!(
        legacy["groups"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.get("title").is_none())
    );
    let response = owner.discover_with_titles(&token).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let with_titles: Value = response.json().await.unwrap();
    let mut expected = legacy;
    expected["groups"][0]["title"] = json!("Такси 🚕");
    expected["groups"][2]["title"] = json!("🚕".repeat(256));
    assert_eq!(with_titles, expected);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_reconciles_owner_saves_and_replays_each_period_from_its_start() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (limiter, capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let archive = issuer.read_token("same-user", false);
    let other = issuer.direct_token(Audience::Api, "second-client", "telegram.read");
    let ab = ["chat:41", "supergroup:41"];
    let cd = ["chat:42", "supergroup:42"];
    owner.select(&generation, 0, &ab).await;
    owner.grant(&generation, 0, "read-client", &ab).await;
    owner
        .grant(&generation, 0, "second-client", &["supergroup:42"])
        .await;
    assert_eq!(refs(&owner.snapshot(&archive).await), ab);

    owner
        .select(&generation, 1, &["supergroup:42", "chat:42"])
        .await;
    let before = limiter.available_tokens();
    assert_eq!(owner.snapshot(&archive).await, json!({"groups":[]}));
    assert!(
        limiter.available_tokens() >= before,
        "ineligible groups spend no membership tokens"
    );
    owner.grant(&generation, 1, "read-client", &cd).await;
    capture.started().await.unwrap();
    record(&capture, GroupRef::Chat(42), 1, "first private body").await;
    record(&capture, GroupRef::Chat(42), 2, "second private body").await;
    let selection = owner.selection().await;
    let initial = owner.snapshot(&archive).await;
    assert_eq!(refs(&initial), cd);
    let c = &initial["groups"][0];
    let d = &initial["groups"][1];
    for entry in [c, d] {
        assert_eq!(entry.as_object().unwrap().len(), 3);
        assert!(!entry["recording_period_id"].as_str().unwrap().is_empty());
        let start = &entry["replay_start"];
        assert_eq!(start.as_object().unwrap().len(), 4);
        assert_eq!(start["state"], "known");
        assert_eq!(start["base_seq"], "0");
        assert!(start["stream_id"].is_string());
    }
    assert_eq!(owner.snapshot(&other).await, json!({"groups":[d]}));
    let page = owner.page(&archive, c).await;
    assert_eq!(page["stream_id"], c["replay_start"]["stream_id"]);
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for (entry, seq, text) in [
        (&entries[0], "1", "first private body"),
        (&entries[1], "2", "second private body"),
    ] {
        assert_eq!(entry["seq"], seq);
        assert_eq!(entry["change"]["text"], text);
    }
    assert_eq!(owner.page(&archive, d).await["entries"], json!([]));
    assert_eq!(owner.snapshot(&archive).await, initial);
    assert_eq!(owner.selection().await, selection);
    assert_eq!(owner.page(&archive, c).await, page);

    owner.select(&generation, 2, &["supergroup:42"]).await;
    owner.select(&generation, 3, &cd).await;
    capture.started().await.unwrap();
    record(&capture, GroupRef::Chat(42), 3, "new period").await;
    let renewed = owner.snapshot(&archive).await;
    let renewed_c = &renewed["groups"][0];
    assert_ne!(renewed_c["recording_period_id"], c["recording_period_id"]);
    assert_eq!(&renewed["groups"][1], d);
    assert_eq!(renewed_c["replay_start"]["base_seq"], "2");
    let page = owner.page(&archive, renewed_c).await;
    let entries = page["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .all(|e| e["seq"].as_str().unwrap().parse::<u64>().unwrap() > 2)
    );
    let bodies: Vec<_> = entries
        .iter()
        .filter_map(|e| e["change"]["text"].as_str())
        .collect();
    assert_eq!(bodies, ["new period"]);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_can_complete_a_snapshot_larger_than_the_token_bucket() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let groups = ["chat:41", "chat:42"];
    let hosted = open_with_limits(root.path(), &groups, 1, 8.0, 1).await;
    let generation = link(&hosted, &issuer).await;
    let (limiter, _capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    owner.select(&generation, 0, &groups[..1]).await;
    limiter.refund(1);
    owner.select(&generation, 1, &groups).await;
    owner.grant(&generation, 0, "read-client", &groups).await;
    limiter.refund(1);
    let token = issuer.read_token("same-user", false);
    assert_eq!(refs(&owner.snapshot(&token).await), groups);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_rechecks_revocation_and_selection_before_publishing() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let gate = Arc::new(GroupProbeGate::default());
    let (limiter, capture) = seed(
        &hosted,
        &generation,
        MetadataFixture {
            group_probe: Some(Arc::clone(&gate)),
            ..dialogs()
        },
    )
    .await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let selected = ["supergroup:41", "supergroup:42"];
    owner.select(&generation, 0, &selected).await;
    owner.grant(&generation, 0, "read-client", &selected).await;
    let before = limiter.available_tokens();
    let pending = pending_snapshot(&owner, &token, &gate).await;
    owner.grant(&generation, 1, "read-client", &[]).await;
    let revoked = pending.await.unwrap().unwrap();
    assert_eq!(revoked.status(), StatusCode::SERVICE_UNAVAILABLE);
    let spent = before - limiter.available_tokens();
    assert!(
        (0.9..=1.0).contains(&spent),
        "only the attempted check is charged: {spent}"
    );
    let body = revoked.text().await.unwrap();
    assert!(!body.contains(selected[0]));
    assert!(!body.contains("Joined supergroup"));
    assert_eq!(owner.snapshot(&token).await, json!({"groups":[]}));

    owner.grant(&generation, 2, "read-client", &selected).await;
    let pending = pending_snapshot(&owner, &token, &gate).await;
    capture.membership_lost(42).await.unwrap();
    gate.release.notify_waiters();
    let lost = pending.await.unwrap().unwrap();
    assert_eq!(lost.status(), StatusCode::SERVICE_UNAVAILABLE);
    let pending = pending_snapshot(&owner, &token, &gate).await;
    let timed_out = pending.await.unwrap().unwrap();
    assert_eq!(timed_out.status(), StatusCode::GATEWAY_TIMEOUT);
    let pending = pending_snapshot(&owner, &token, &gate).await;
    owner.select(&generation, 1, &[]).await;
    gate.release.notify_waiters();
    let removed = pending.await.unwrap().unwrap();
    assert_eq!(removed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!removed.text().await.unwrap().contains(selected[0]));
    assert_eq!(owner.snapshot(&token).await, json!({"groups":[]}));
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_survives_restart_and_distinguishes_lost_membership_from_failed_checks() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (_, capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let groups = ["chat:41", "chat:42", "supergroup:41", "supergroup:42"];
    owner.select(&generation, 0, &groups).await;
    owner.grant(&generation, 0, "read-client", &groups).await;
    let original = owner.snapshot(&token).await;
    assert_eq!(refs(&original), groups);
    drop(capture);
    stop(hosted, owner, &mut issuer).await;

    let hosted = open_with_limits(
        root.path(),
        &["chat:41", "chat:42", "supergroup:42"],
        100,
        0.001,
        30,
    )
    .await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let response = owner.discover(&token).send().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "cold reader"
    );
    let left = tl::types::Chat {
        left: true,
        ..basic_group(41)
    };
    let minimal = tl::types::Channel {
        min: true,
        ..supergroup(42)
    };
    let (limiter, _capture) = seed(
        &hosted,
        &generation,
        MetadataFixture {
            dialogs: vec![left.into(), basic_group(42).into(), minimal.into()],
            ..MetadataFixture::default()
        },
    )
    .await;
    let transient = owner.discover(&token).send().await.unwrap();
    assert_eq!(transient.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!transient.text().await.unwrap().contains("chat:"));
    owner
        .grant(
            &generation,
            1,
            "read-client",
            &["chat:41", "chat:42", "supergroup:41"],
        )
        .await;
    assert_eq!(
        owner.snapshot(&token).await,
        json!({"groups":[original["groups"][1]]})
    );

    let available = limiter.available_tokens().floor() as u32;
    limiter.acquire(available - 1).await.unwrap();
    let before = limiter.available_tokens();
    assert!((1.0..2.0).contains(&before));
    let limited = owner.discover(&token).send().await.unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let after = limiter.available_tokens();
    assert!(
        after >= before,
        "refused two-group snapshot spent its last token"
    );
    let retry: u64 = limited.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(after + retry as f64 * hosted.config.rate_limiting.refill_rate >= 2.0);
    assert!(!limited.text().await.unwrap().contains("chat:"));
    limiter.refund(30);
    owner
        .owner_headers(owner.http.delete(format!("{}/v1/account/link", owner.base)))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = link(&hosted, &issuer).await;
    let (_, _replacement_capture) = seed(&hosted, &replacement, dialogs()).await;
    owner.select(&replacement, 0, &["chat:42"]).await;
    owner
        .grant(&replacement, 0, "read-client", &["chat:42"])
        .await;
    let snapshot = owner.snapshot(&token).await;
    let new_group = &snapshot["groups"][0];
    let old_group = &original["groups"][1];
    assert_ne!(
        new_group["recording_period_id"],
        old_group["recording_period_id"]
    );
    assert_ne!(
        new_group["replay_start"]["stream_id"],
        old_group["replay_start"]["stream_id"]
    );
    assert_eq!(
        owner.changes(&token, old_group).await.status(),
        StatusCode::GONE
    );
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_advertises_the_first_retained_sequence_after_truncation() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (_, capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    owner.select(&generation, 0, &["chat:42"]).await;
    owner
        .grant(&generation, 0, "read-client", &["chat:42"])
        .await;
    let original = owner.snapshot(&token).await;
    capture.started().await.unwrap();
    let group = GroupRef::Chat(42);
    let text = "a".repeat(4000);
    let batch: Vec<_> = (1..=80)
        .map(|id| frame(update(message(group, id, &text), group, 100 + id, false)))
        .collect();
    capture.observe(&batch, &[], &[], false).await.unwrap();
    let snapshot = owner.snapshot(&token).await;
    let row = &snapshot["groups"][0];
    assert_eq!(
        row["recording_period_id"],
        original["groups"][0]["recording_period_id"]
    );
    let start = &row["replay_start"];
    assert_eq!(start["state"], "truncated");
    let base: u64 = start["base_seq"].as_str().unwrap().parse().unwrap();
    assert!((1..80).contains(&base));
    let page = owner.page(&token, row).await;
    assert_eq!(page["entries"][0]["seq"], (base + 1).to_string());
    let expired = owner.changes(&token, &original["groups"][0]).await;
    assert_eq!(expired.status(), StatusCode::GONE);
    let expired: Value = expired.json().await.unwrap();
    assert_eq!(expired["base_cursor"], start["base_cursor"]);
    hosted.cancellation.cancel();
}

#[tokio::test]
async fn discovery_reports_unknown_for_untagged_legacy_history_and_proves_an_empty_start() {
    let mut issuer = Issuer::start().await;
    let root = tempfile::tempdir().unwrap();
    let hosted = open(root.path()).await;
    let generation = link(&hosted, &issuer).await;
    let (_, capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let token = issuer.read_token("same-user", false);
    let groups = ["chat:42", "supergroup:42"];
    owner.select(&generation, 0, &groups).await;
    owner.grant(&generation, 0, "read-client", &groups).await;
    capture.started().await.unwrap();
    record(&capture, GroupRef::Chat(42), 1, "untagged history").await;
    drop(capture);
    stop(hosted, owner, &mut issuer).await;
    {
        let db = libsql::Builder::new_local(root.path().join("group-journal.db"))
            .build()
            .await
            .unwrap()
            .connect()
            .unwrap();
        db.execute_transactional_batch(
            "DROP TABLE group_recording_periods; DROP TABLE group_period_restore; PRAGMA user_version = 2;",
        )
        .await
        .expect("pre-discovery journal schema");
    }
    let hosted = open(root.path()).await;
    let (_, _capture) = seed(&hosted, &generation, dialogs()).await;
    let owner = Owner::sign_in(&mut issuer, &hosted).await;
    let snapshot = owner.snapshot(&token).await;
    assert_eq!(refs(&snapshot), groups);
    let old = &snapshot["groups"][0];
    assert_eq!(old["replay_start"], json!({"state":"unknown"}));
    assert!(!old["recording_period_id"].as_str().unwrap().is_empty());
    let empty = &snapshot["groups"][1];
    assert_eq!(empty["replay_start"]["state"], "known");
    assert_eq!(empty["replay_start"]["base_seq"], "0");
    assert_eq!(owner.page(&token, empty).await["entries"], json!([]));
    hosted.cancellation.cancel();
}
