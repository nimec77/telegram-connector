use super::*;

const MEMBERSHIPS: &str = "group-memberships";

fn no_connection() -> Value {
    json!({"status":"connection_required","complete":false,"groups":[]})
}

impl Fixture {
    fn membership_request(&self) -> RequestBuilder {
        self.server
            .backend(MEMBERSHIPS)
            .json(&json!({"telegram_user_id":"101","session_binding":self.binding}))
    }

    async fn memberships(&self) -> Value {
        body(self.membership_request().send().await.unwrap()).await
    }
}

#[tokio::test]
async fn memberships_are_private_and_do_not_accept_target_parameters() {
    let f = Fixture::start(BOTH, &[(42, true), (43, false)], 4).await;
    for header in ["Origin", "Cookie", "Authorization"] {
        let result = f
            .membership_request()
            .header(header, "browser")
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), 401);
        assert_eq!(
            result.headers()["www-authenticate"],
            "Basic realm=\"telegram-backend\""
        );
    }
    let request = json!({"telegram_user_id":"101","session_binding":f.binding});
    let other = f
        .server
        .http
        .post(format!("{}/v1/telegram/{MEMBERSHIPS}", f.server.url))
        .basic_auth("other", Some(OTHER))
        .json(&request);
    assert_eq!(body(other.send().await.unwrap()).await, no_connection());
    for invalid in [
        json!({"telegram_user_id":"101"}),
        json!({"telegram_user_id":"101","session_binding":fresh()}),
        json!({"telegram_user_id":"202","session_binding":f.binding}),
    ] {
        assert_eq!(
            body(
                f.server
                    .backend(MEMBERSHIPS)
                    .json(&invalid)
                    .send()
                    .await
                    .unwrap()
            )
            .await,
            no_connection()
        );
    }
    for key in [
        "group_ref",
        "group_refs",
        "username",
        "invite",
        "generation",
        "client_id",
    ] {
        let mut bad = request.clone();
        bad[key] = json!("external");
        assert_eq!(
            f.server
                .backend(MEMBERSHIPS)
                .json(&bad)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    for bad in [
        json!(["101", fresh()]),
        json!({"telegram_user_id":"01"}),
        json!({"telegram_user_id":"101","session_binding":null}),
        json!({"telegram_user_id":"101","session_binding":"invalid"}),
    ] {
        assert_eq!(
            f.server
                .backend(MEMBERSHIPS)
                .json(&bad)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        f.server
            .backend("group-memberships?group_ref=supergroup:42")
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let disabled = Server::new(false).await;
    assert_eq!(
        disabled
            .backend(MEMBERSHIPS)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"not_member","join_action":"manual"}
        ]})
    );
}

#[tokio::test]
async fn memberships_preserve_proven_rows_and_exclude_unrelated_groups() {
    let f = Fixture::start(BOTH, &[(42, true), (99, true)], 8).await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"unavailable","reason":"unresolved_peer","join_action":"manual"}
        ]})
    );
    assert_eq!(
        f.check().await,
        json!({"status":"eligible","complete":false,"group_refs":["supergroup:42"]})
    );
}

#[tokio::test]
async fn memberships_reassigned_name_cannot_fall_back_to_a_cached_match() {
    let f = Fixture::configured(
        BOTH,
        &[(42, true), (43, true)],
        10,
        Some(json!({"supergroup:42":"fixture_alias"})),
        |metadata| {
            let mut wrong = raw_tl_channel(99, "other title", Some("fixture_alias"));
            wrong.megagroup = true;
            wrong.broadcast = false;
            wrong.access_hash = Some(99);
            metadata.dialogs.push(wrong.into());
        },
    )
    .await;
    assert_eq!(
        f.check().await,
        json!({"status":"eligible","complete":false,"group_refs":["supergroup:43"]})
    );
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"unavailable","join_action":"manual","reason":"target_mismatch"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
}

fn pinned() -> Value {
    json!({"supergroup:42":"fixture_alias","supergroup:43":"second_alias"})
}

fn name_groups(metadata: &mut MetadataFixture) {
    for row in &mut metadata.dialogs {
        let grammers_client::tl::enums::Chat::Channel(group) = row else {
            panic!("test channel")
        };
        group.username = Some(
            if group.id == 42 {
                "Fixture_Alias"
            } else {
                "second_alias"
            }
            .into(),
        );
        group.access_hash = Some(7000 + group.id);
    }
}

#[tokio::test]
async fn memberships_cold_pins_charge_each_read_and_leave_consent_untouched() {
    let f = Fixture::configured(
        BOTH,
        &[(43, false), (42, true)],
        12,
        Some(pinned()),
        name_groups,
    )
    .await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"not_member","join_action":"manual"}
        ]})
    );
    assert_eq!(
        f.check().await,
        json!({"status":"eligible","complete":true,"group_refs":["supergroup:42"]})
    );
    let hosted = success(f.server.state.hosted());
    let lease = success(hosted.recording_lease(&f.generation));
    assert!(lease.limiter().available_tokens() < 1.0);
    let response = f.membership_request().send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert!(
        response.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );
    let db = hosted.store.db.lock().await;
    let mut rows = db
        .query(
            "SELECT (SELECT count(*) FROM group_send_grants) +
        (SELECT count(*) FROM native_writers) + (SELECT count(*) FROM group_send_operations)",
            (),
        )
        .await
        .unwrap();
    assert_eq!(
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
        0
    );
    let memory = success(success(f.server.state.direct()).memory());
    assert!(memory.requests.is_empty() && memory.codes.is_empty());
}

#[tokio::test]
async fn memberships_missing_alias_never_uses_a_private_peer_or_spends_the_skipped_lookup() {
    let f = Fixture::configured(
        BOTH,
        &[(42, true), (43, true)],
        6,
        Some(pinned()),
        |metadata| {
            name_groups(metadata);
            let grammers_client::tl::enums::Chat::Channel(group) = &mut metadata.dialogs[0] else {
                unreachable!()
            };
            group.username = None;
        },
    )
    .await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"unavailable","join_action":"manual","reason":"unresolved_peer"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
    let hosted = success(f.server.state.hosted());
    let lease = success(hosted.recording_lease(&f.generation));
    assert!((1.0..2.0).contains(&lease.limiter().available_tokens()));
}

#[tokio::test]
async fn memberships_filter_before_lookup_and_reject_revoked_bindings() {
    let f = Fixture::configured(
        &["supergroup:42", "supergroup:99"],
        &[(42, true), (43, true), (99, true)],
        4,
        Some(pinned()),
        name_groups,
    )
    .await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"}
        ]})
    );
    let hosted = success(f.server.state.hosted());
    assert!(!success(
        tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(false)).await
    ));
    assert_eq!(f.memberships().await, no_connection());
}

#[tokio::test]
async fn memberships_timeout_is_local_unless_the_owner_check_fails() {
    for self_timeout in [false, true] {
        let f = Fixture::configured(
            BOTH,
            &[(42, true), (43, true)],
            6,
            Some(pinned()),
            |fixture| {
                name_groups(fixture);
                if self_timeout {
                    fixture.personal_id = None;
                }
            },
        )
        .await;
        if !self_timeout {
            f.gate.arm();
        }
        let pending = tokio::spawn(f.membership_request().send());
        if self_timeout {
            let lease = success(success(f.server.state.hosted()).recording_lease(&f.generation));
            tokio::time::timeout(Duration::from_secs(2), async {
                while lease.limiter().available_tokens() > 1.0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("self check admission");
        } else {
            tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
                .await
                .expect("group probe");
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3)).await;
        tokio::time::resume();
        let response = pending.await.unwrap().unwrap();
        if self_timeout {
            assert_eq!(response.status(), 504);
            assert_eq!(
                response.json::<Value>().await.unwrap(),
                json!({"error":{"code":"timeout"}})
            );
        } else {
            assert_eq!(
                body(response).await,
                json!({"status":"ok","complete":false,"groups":[
                    {"group_ref":"supergroup:42","membership":"unavailable","join_action":"none","reason":"timeout"},
                    {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
                ]})
            );
        }
    }
}

#[tokio::test]
async fn memberships_fail_closed_after_concurrent_owner_or_binding_changes() {
    for change in ["identity", "revocation", "unlink", "replacement"] {
        let f = Fixture::configured(
            BOTH,
            &[(42, true), (43, true)],
            12,
            Some(pinned()),
            name_groups,
        )
        .await;
        f.gate.arm();
        let pending = tokio::spawn(f.membership_request().send());
        tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
            .await
            .expect("group probe");
        let hosted = success(f.server.state.hosted());
        match change {
            "identity" => f.owner.store(202, Ordering::SeqCst),
            "revocation" => {
                assert!(!success(
                    tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(
                        false
                    ))
                    .await
                ));
                assert_eq!(f.memberships().await, no_connection());
            }
            _ => {
                let _lock = hosted.transition.try_lock().expect("no lock over network");
                hosted
                    .store
                    .retire(DIRECT_ISSUER, "101", unix_now().unwrap())
                    .await
                    .unwrap();
                if change == "replacement" {
                    connect(hosted).await;
                }
            }
        }
        f.gate.release.notify_one();
        assert_eq!(
            body(pending.await.unwrap().unwrap()).await,
            no_connection(),
            "{change}"
        );
    }
}

#[tokio::test]
async fn memberships_shared_service_failure_has_no_rows() {
    let f = Fixture::start(BOTH, &[(42, true)], 4).await;
    success(f.server.state.hosted()).cancellation.cancel();
    let result = f.membership_request().send().await.unwrap();
    assert_eq!(result.status(), 503);
    assert_eq!(
        result.json::<Value>().await.unwrap(),
        json!({"error":{"code":"unavailable"}})
    );
}

#[tokio::test]
async fn disabled_writer_policy_precedes_opaque_validation_as_in_v040() {
    let server = Server::new(false).await;
    let request = json!({"telegram_user_id":"101","session_binding":"invalid"});
    assert_eq!(
        server
            .backend(PATH)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}
