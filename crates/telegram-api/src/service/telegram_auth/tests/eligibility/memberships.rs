use super::*;

const MEMBERSHIPS: &str = "group-memberships";

#[path = "joined_list.rs"]
mod joined_list;

fn no_connection() -> Value {
    json!({"status":"connection_required","complete":false,"groups":[]})
}

impl Fixture {
    async fn cold(groups: &[&str], visible: &[(i64, bool)], tokens: u32) -> Self {
        Self::with_discovery(groups, visible, tokens, None, true, cold_groups).await
    }

    fn membership_request(&self) -> RequestBuilder {
        self.server
            .backend(MEMBERSHIPS)
            .json(&json!({"telegram_user_id":"101","session_binding":self.binding}))
    }

    async fn memberships(&self) -> Value {
        body(self.membership_request().send().await.unwrap()).await
    }
}

fn cold_groups(metadata: &mut MetadataFixture) {
    metadata.cold_group_ids = vec![42, 43];
    for row in &mut metadata.dialogs {
        let grammers_client::tl::enums::Chat::Channel(group) = row else {
            panic!("test channel")
        };
        group.access_hash = Some(7000 + group.id);
    }
}

#[tokio::test]
async fn memberships_discovery_rechecks_only_cold_pins_and_creates_no_access() {
    // Each route pays two identity checks, two targeted reads, a shared page and two rechecks.
    let f = Fixture::cold(BOTH, &[(43, true), (99, true), (42, true)], 14).await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
    assert_eq!(
        f.check().await,
        json!({"status":"eligible","complete":true,"group_refs":["supergroup:42","supergroup:43"]})
    );
    let hosted = success(f.server.state.hosted());
    let lease = success(hosted.recording_lease(&f.generation));
    assert!(lease.limiter().available_tokens() < 1.0);
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn memberships_discovery_is_scoped_to_the_registration_and_group_ceiling() {
    let f = Fixture::cold(
        &["supergroup:42", "supergroup:99"],
        &[(99, true), (43, true), (42, true)],
        8,
    )
    .await;
    let hosted = success(f.server.state.hosted());
    let other = success(tokens::bind_session(hosted, "other", f.generation.id()).await);
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"}
        ]})
    );
    // The other registration has its own binding for this same account, but no opt-in.
    let response = f
        .server
        .http
        .post(format!("{}/v1/telegram/{MEMBERSHIPS}", f.server.url))
        .basic_auth("other", Some(OTHER))
        .json(&json!({"telegram_user_id":"101","session_binding":other}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        body(response).await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"unavailable","reason":"unresolved_peer","join_action":"manual"}
        ]})
    );
}

#[tokio::test]
async fn memberships_discovery_keeps_absence_unknown_and_preserves_a_positive() {
    let f = Fixture::cold(BOTH, &[(42, true), (99, true)], 14).await;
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
    let missing = Fixture::cold(BOTH, &[(99, true)], 6).await;
    assert_eq!(
        missing.check().await,
        json!({"status":"unknown","complete":false,"group_refs":[]})
    );
}

#[tokio::test]
async fn memberships_discovery_skips_a_missing_alias_even_on_the_same_page() {
    let f = Fixture::with_discovery(
        BOTH,
        &[(42, true), (43, true)],
        6,
        Some(json!({"supergroup:42":"fixture_alias"})),
        true,
        cold_groups,
    )
    .await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"unavailable","join_action":"manual","reason":"unresolved_peer"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
}

#[tokio::test]
async fn memberships_discovery_only_spends_extra_tokens_when_needed() {
    let f = Fixture::with_discovery(BOTH, &[(42, true), (43, false)], 4, None, true, |_| {}).await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"not_member","join_action":"manual"}
        ]})
    );
    let cold = Fixture::cold(BOTH, &[(42, true), (43, true)], 6).await;
    let response = cold.membership_request().send().await.unwrap();
    assert_eq!(response.status(), 429);
    let retry = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    // The next request starts from the beginning. With one unused identity
    // token refunded, at least six more are necessary at 0.001 tokens/s.
    assert!(
        retry > 5900,
        "retry hint covers only part of the next check: {retry}"
    );
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":{"code":"rate_limited","retry_after_seconds":retry}})
    );
    assert_no_writes(&cold).await;
}

#[tokio::test]
async fn memberships_revalidate_optional_diagnostics() {
    let trace = || DiscoveryOptions {
        enabled: true,
        diagnostics: true,
        ..DiscoveryOptions::default()
    };
    let f = Fixture::with_options(
        BOTH,
        &[(42, true), (99, true)],
        14,
        None,
        trace(),
        cold_groups,
    )
    .await;
    assert_eq!(
        f.memberships().await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"unavailable","reason":"unresolved_peer","join_action":"manual"}
        ]})
    );
    // A revoked binding must discard evidence, including from a completed recheck.
    f.gate.arm();
    let pending = tokio::spawn(f.membership_request().send());
    tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
        .await
        .expect("recheck");
    let hosted = success(f.server.state.hosted());
    assert!(!success(
        tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(false)).await
    ));
    f.gate.release.notify_one();
    assert_eq!(body(pending.await.unwrap().unwrap()).await, no_connection());
    let warm = Fixture::with_options(
        BOTH,
        &[(42, true), (43, false)],
        5,
        Some(json!({"supergroup:42":"fixture_alias"})),
        trace(),
        name_groups,
    )
    .await;
    assert_eq!(
        warm.check().await,
        json!({"status":"eligible","complete":true,"group_refs":["supergroup:42"]})
    );
    assert_no_writes(&warm).await;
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
        json!({"telegram_user_id":"101","session_binding":f.binding,"membership_dialog_discovery":true}),
        json!({"telegram_user_id":"101","session_binding":f.binding,"membership_discovery_diagnostics":true}),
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
    assert_reassigned_pin(false).await;
}

#[tokio::test]
async fn memberships_discovery_never_bypasses_a_reassigned_name() {
    assert_reassigned_pin(true).await;
}

async fn assert_reassigned_pin(discovery: bool) {
    let f = Fixture::with_discovery(
        BOTH,
        &[(42, true), (43, true)],
        if discovery { 12 } else { 10 },
        Some(json!({"supergroup:42":"fixture_alias"})),
        discovery,
        |metadata| {
            if discovery {
                cold_groups(metadata);
            }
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
    assert_no_writes(&f).await;
}

async fn assert_no_writes(f: &Fixture) {
    let hosted = success(f.server.state.hosted());
    let db = hosted.store.db.lock().await;
    let mut rows = db
        .query(
            "SELECT (SELECT count(*) FROM group_send_grants) +
        (SELECT count(*) FROM native_writers) + (SELECT count(*) FROM group_send_operations) +
        (SELECT count(*) FROM join_operations)",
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
    for (self_timeout, discovery) in [(false, false), (true, false), (false, true)] {
        let visible = &[(42, true), (43, true)];
        let f = if discovery {
            Fixture::cold(BOTH, visible, 7).await
        } else {
            Fixture::configured(BOTH, visible, 6, Some(pinned()), |fixture| {
                name_groups(fixture);
                if self_timeout {
                    fixture.personal_id = None;
                }
            })
            .await
        };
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
    assert_account_changes(false).await;
}

#[tokio::test]
async fn memberships_discovery_discards_results_after_owner_or_binding_changes() {
    assert_account_changes(true).await;
}

async fn assert_account_changes(discovery: bool) {
    for change in ["identity", "revocation", "unlink", "replacement"] {
        let visible = &[(42, true), (43, true)];
        let f = if discovery {
            Fixture::cold(BOTH, visible, 12).await
        } else {
            Fixture::configured(BOTH, visible, 12, Some(pinned()), name_groups).await
        };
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
