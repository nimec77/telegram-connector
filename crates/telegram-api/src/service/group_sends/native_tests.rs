use super::*;
use crate::identity::{DIRECT_ISSUER, unix_now};
use crate::service::telegram_auth::{self, tokens};

impl Server {
    async fn native(settings: Value) -> Self {
        let mut config: HostedConfig = serde_json::from_value(settings).expect("writer settings");
        config.set_group_send_key(secrecy::SecretString::from("a".repeat(32)));
        let hosted = Hosted::open_direct(config)
            .await
            .unwrap_or_else(|err| panic!("open: {:?}", err.0));
        tokens::recover(&hosted)
            .await
            .unwrap_or_else(|err| panic!("recover: {:?}", err.0));
        let generation = if let Some(existing) = hosted
            .store
            .active(DIRECT_ISSUER, "101")
            .await
            .expect("active")
        {
            existing
        } else {
            let pending = hosted.store.start_direct().await.expect("start");
            hosted
                .store
                .begin_verification(&pending, unix_now().expect("time"))
                .await
                .expect("verifying");
            hosted
                .store
                .activate_direct(&pending, 101, None)
                .await
                .expect("activate")
        };
        let state = telegram_auth::test_state(Arc::clone(&hosted));
        let app = telegram_auth::router(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
        let base = format!("http://{}", listener.local_addr().expect("port"));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        Self {
            hosted,
            generation,
            base,
            task,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(6))
                .build()
                .expect("client"),
        }
    }

    async fn native_tokens(&self) -> (String, String) {
        self.grant(0, &["supergroup:42"]).await;
        self.current_native_tokens().await
    }

    async fn current_native_tokens(&self) -> (String, String) {
        let _guard = self.hosted.transition.lock().await;
        let (grant, _) = self
            .hosted
            .store
            .load_group_send_grant(&self.generation, "writer")
            .await
            .expect("grant");
        let credentials = tokens::issue(&self.hosted, "writer", "101", &grant)
            .await
            .unwrap_or_else(|err| panic!("issue: {:?}", err.0));
        let wire = serde_json::to_value(credentials).expect("writer response");
        (
            wire["access_token"].as_str().expect("access").to_owned(),
            wire["refresh_token"].as_str().expect("refresh").to_owned(),
        )
    }

    fn context(&self, token: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/v1/group-sends/context", self.base))
            .bearer_auth(token)
    }
}

#[tokio::test]
async fn native_writer_context_is_bearer_only_and_resolution_precedes_lease() {
    let root = tempfile::tempdir().expect("root");
    let server = Server::native(config(root.path())).await;
    let (access, refresh) = server.native_tokens().await;
    let response = server.context(&access).send().await.expect("request");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.expect("context"),
        json!({
            "telegram_user_id":"101", "generation":server.generation.id(),
            "revision":1,"group_refs":["supergroup:42"]
        })
    );
    for invalid in [
        server.context(&refresh),
        server
            .context(&access)
            .header("Authorization", format!("Bearer {access}")),
        server.context(&access).header("Cookie", "owner=attacker"),
    ] {
        assert_eq!(invalid.send().await.expect("refuse").status(), 401);
    }
    for path in [
        "/v1/messages/send",
        "/v1/messages/send-media",
        "/v1/uploads",
    ] {
        let response = server
            .http
            .post(format!("{}{path}", server.base))
            .bearer_auth(&access)
            .json(&json!({}))
            .send()
            .await
            .expect("unsupported operation");
        assert_eq!(response.status(), 404);
    }
    let mut wrong = server.body(1);
    wrong["expected_telegram_user_id"] = json!("202");
    assert_eq!(
        server
            .post(&access, &wrong)
            .send()
            .await
            .expect("wrong account")
            .status(),
        409
    );
    wrong["expected_telegram_user_id"] = json!("101");
    wrong["group_ref"] = json!("supergroup:99");
    assert_eq!(
        server
            .post(&access, &wrong)
            .send()
            .await
            .expect("wrong target")
            .status(),
        403
    );
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn native_writer_spent_refresh_remains_spent_after_restart() {
    let root = tempfile::tempdir().expect("root");
    let server = Server::native(config(root.path())).await;
    let (_, old) = server.native_tokens().await;
    let rotated = tokens::refresh(&server.hosted, "writer", &old)
        .await
        .unwrap_or_else(|err| panic!("rotate: {:?}", err.0));
    let wire = serde_json::to_value(rotated).expect("response");
    let access = wire["access_token"].as_str().expect("access");
    server.stop().await;
    let restarted = Server::native(config(root.path())).await;
    assert_eq!(
        restarted
            .context(access)
            .send()
            .await
            .expect("current")
            .status(),
        200
    );
    assert!(
        tokens::refresh(&restarted.hosted, "writer", &old)
            .await
            .is_err()
    );
    assert_eq!(
        restarted
            .context(access)
            .send()
            .await
            .expect("revoked")
            .status(),
        401
    );
}

#[tokio::test]
async fn native_writer_rotation_or_revoke_stops_a_prepared_dispatch() {
    for (revoke, peer_invalid) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().expect("root");
        let server = Server::native(config(root.path())).await;
        let transport = Transport::with_lookup_failure(peer_invalid);
        transport.pause_before.store(true, Ordering::Release);
        let _session = server.seed(Arc::clone(&transport)).await;
        let (access, refresh) = server.native_tokens().await;
        let body = server.body(2);
        let sending = tokio::spawn(server.post(&access, &body).send());
        barrier(&transport.preparing).await;
        transport.check_reads();
        if revoke {
            assert!(
                tokens::revoke(&server.hosted, "writer", &access)
                    .await
                    .is_ok()
            );
        } else {
            // Rotation invalidates only the bearer. The owner generation and
            // consent revision stay unchanged, so rechecking both is insufficient.
            assert!(
                tokens::refresh(&server.hosted, "writer", &refresh)
                    .await
                    .is_ok()
            );
        }
        transport.release.notify_one();
        let refusal = sending.await.expect("worker").expect("response");
        assert_eq!(refusal.status(), 403);
        assert_eq!(
            refusal.json::<Value>().await.expect("refusal")["error"]["delivery"],
            "not_sent"
        );
        assert_eq!(transport.calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            server.context(&access).send().await.expect("old").status(),
            401
        );
    }
}

#[tokio::test]
async fn native_writer_lost_response_recovers_after_restart_without_resubmission() {
    for peer_invalid in [false, true] {
        native_lost_response(peer_invalid).await;
    }
}

async fn native_lost_response(peer_invalid: bool) {
    let root = tempfile::tempdir().expect("root");
    let server = Server::native(config(root.path())).await;
    let transport = Transport::with_lookup_failure(peer_invalid);
    transport.pause_after.store(true, Ordering::Release);
    let _session = server.seed(Arc::clone(&transport)).await;
    let (access, refresh) = server.native_tokens().await;
    let body = server.body(3);
    let sending = tokio::spawn(server.post(&access, &body).send());
    barrier(&transport.enqueued).await;
    assert_eq!(
        server
            .post(&access, &body)
            .send()
            .await
            .expect("duplicate")
            .status(),
        202
    );
    sending.abort();
    let _ = sending.await;
    assert_eq!(
        server
            .status(&access, &body)
            .send()
            .await
            .expect("pending")
            .status(),
        202
    );
    transport.ack.notify_one();
    let receipt = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let response = server.status(&access, &body).send().await.expect("lookup");
            if response.status() != 202 {
                assert_eq!(response.status(), 200);
                break response.json::<Value>().await.expect("receipt");
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("durable receipt");
    assert_eq!(receipt["delivery"], "sent");
    assert_eq!(receipt["reply_to_message_id"], 812);
    server.stop().await;
    let restarted = Server::native(config(root.path())).await;
    let rotated = tokens::refresh(&restarted.hosted, "writer", &refresh)
        .await
        .unwrap_or_else(|err| panic!("rotate: {:?}", err.0));
    let wire = serde_json::to_value(rotated).expect("wire");
    let access = wire["access_token"].as_str().expect("access");
    for route in [
        restarted.status(access, &body),
        restarted.post(access, &body),
    ] {
        assert_eq!(
            route
                .send()
                .await
                .expect("lookup")
                .json::<Value>()
                .await
                .expect("receipt"),
            receipt
        );
    }
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
    transport.check_reads();
    assert_eq!(restarted.hosted.lease_attempts.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn native_writer_suspension_removal_or_narrowing_cannot_restore_rights() {
    for change in ["disabled", "removed", "ceiling"] {
        let root = tempfile::tempdir().expect("root");
        let server = Server::native(config(root.path())).await;
        let (access, refresh) = server.native_tokens().await;
        server.stop().await;
        let mut reduced = config(root.path());
        match change {
            "disabled" => reduced["sending_enabled"] = json!(false),
            "removed" => {
                reduced["registered_clients"] = json!(["other"]);
                reduced["group_text_clients"] = json!({"other":["supergroup:42"]});
            }
            _ => reduced["group_text_clients"] = json!({"writer":["supergroup:43"]}),
        }
        let restricted = Server::native(reduced).await;
        assert!(
            restricted
                .context(&access)
                .send()
                .await
                .expect("disabled")
                .status()
                .is_client_error()
        );
        restricted.stop().await;
        let restored = Server::native(config(root.path())).await;
        assert!(
            tokens::refresh(&restored.hosted, "writer", &refresh)
                .await
                .is_err()
        );
        assert_eq!(
            restored
                .context(&access)
                .send()
                .await
                .expect("restored")
                .status(),
            401
        );
        let (grant, _) = restored
            .hosted
            .store
            .load_group_send_grant(&restored.generation, "writer")
            .await
            .expect("consent");
        assert!(grant.group_refs.is_empty());
        assert_eq!(grant.revision, 2);
    }
}

#[tokio::test]
async fn native_two_group_receipts_remain_scoped_after_restart_and_narrowing() {
    let root = tempfile::tempdir().expect("root");
    let mut settings = config(root.path());
    let groups = ["supergroup:42", "supergroup:43"];
    settings["eligible_groups"] = json!(groups);
    settings["group_text_clients"]["writer"] = json!(groups);
    settings["group_send_generation_limit"] = json!(2);
    let server = Server::native(settings.clone()).await;
    let transport = Arc::new(Transport::default());
    let session = server.seed(Arc::clone(&transport)).await;
    server.grant(0, &groups).await;
    let (access, _) = server.current_native_tokens().await;
    let first = server.body(1);
    let mut second = server.body(2);
    second["group_ref"] = json!(groups[1]);
    for request in [&first, &second] {
        let receipt = server
            .post(&access, request)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(receipt["delivery"], "sent");
        assert_eq!(receipt["group_ref"], request["group_ref"]);
        assert_eq!(receipt["reply_to_message_id"], 812);
    }
    let mut changed = second.clone();
    changed["operation_id"] = first["operation_id"].clone();
    assert_eq!(
        server
            .post(&access, &changed)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        server
            .post(&access, &server.body(3))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(transport.calls.load(Ordering::Relaxed), 2);
    server.stop().await;
    drop(session);

    let server = Server::native(settings.clone()).await;
    let other = {
        let _guard = server.hosted.transition.lock().await;
        let store = &server.hosted.store;
        let pending = store.start_direct().await.unwrap();
        store
            .begin_verification(&pending, unix_now().unwrap())
            .await
            .unwrap();
        let gen_b = store.activate_direct(&pending, 202, None).await.unwrap();
        let grant = store
            .replace_group_send_grant(
                &gen_b,
                "writer",
                crate::contracts::ReplaceGroupSendGrant {
                    generation: gen_b.id().into(),
                    expected_revision: 0,
                    group_refs: vec![groups[1].into()],
                },
            )
            .await
            .unwrap();
        let issued = tokens::issue(&server.hosted, "writer", "202", &grant)
            .await
            .unwrap_or_else(|err| panic!("second owner: {:?}", err.0));
        serde_json::to_value(issued).unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        server
            .status(&other, &second)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        server
            .status(&access, &second)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    server.grant(1, &groups[..1]).await;
    assert_eq!(server.context(&access).send().await.unwrap().status(), 401);
    let (new_access, _) = server.current_native_tokens().await;
    assert_eq!(
        server
            .status(&new_access, &first)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        server
            .status(&new_access, &second)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(server.context(&other).send().await.unwrap().status(), 200);
    assert_eq!(server.hosted.lease_attempts.load(Ordering::Relaxed), 0);
    server.stop().await;

    settings["eligible_groups"] = json!([groups[0]]);
    let reduced = Server::native(settings).await;
    assert_eq!(
        reduced.context(&new_access).send().await.unwrap().status(),
        200
    );
    assert_eq!(reduced.context(&other).send().await.unwrap().status(), 401);
    assert_eq!(
        reduced
            .status(&new_access, &first)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(transport.calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn native_two_group_ceiling_change_requires_new_consent_without_reviving_old_access() {
    let root = tempfile::tempdir().unwrap();
    let mut wide = config(root.path());
    let both = ["supergroup:42", "supergroup:43"];
    wide["group_text_clients"]["writer"] = json!(both);
    let server = Server::native(wide.clone()).await;
    server.grant(0, &both).await;
    let (access, refresh) = server.current_native_tokens().await;
    server.stop().await;

    let mut narrow = wide.clone();
    narrow["eligible_groups"] = json!(["supergroup:42"]);
    let server = Server::native(narrow).await;
    assert_eq!(server.context(&access).send().await.unwrap().status(), 401);
    assert!(
        tokens::refresh(&server.hosted, "writer", &refresh)
            .await
            .is_err()
    );
    server.grant(2, &both[..1]).await;
    let (fresh, _) = server.current_native_tokens().await;
    server.stop().await;

    let server = Server::native(wide).await;
    let ctx = server
        .context(&fresh)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ctx["group_refs"], json!(["supergroup:42"]));
    assert_eq!(server.context(&access).send().await.unwrap().status(), 401);
}
