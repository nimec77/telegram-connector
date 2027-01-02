//! End-to-end private route checks using a retained account with scripted dialog pages.

use super::*;
use grammers_client::tl;
use grammers_client::tl::enums::messages::Dialogs;
use telegram_core::telegram::client::metadata_fixture::{JoinedListPages, group_dialog};
use telegram_core::test_helpers::raw_tl_message;

fn joined(id: i64) -> tl::types::Channel {
    let mut row = raw_tl_channel(id, "unrelated private title", None);
    row.megagroup = true;
    row.broadcast = false;
    row.access_hash = None;
    row
}

// Client::iter_dialogs sends one unfiltered request per page. Folder
// membership belongs to the returned dialog, never the request selector.
fn terminal(regular: &[i64], archived: &[i64]) -> (Option<i32>, Dialogs) {
    let mut dialogs = Vec::new();
    let mut chats = Vec::new();
    for (folder, ids) in [(None, regular), (Some(1), archived)] {
        for &id in ids {
            let tl::enums::Dialog::Dialog(mut d) = group_dialog(id) else {
                unreachable!()
            };
            d.folder_id = folder;
            dialogs.push(d.into());
            chats.push(joined(id).into());
        }
    }
    (
        None,
        tl::types::messages::Dialogs {
            dialogs,
            chats,
            messages: vec![],
            users: vec![],
        }
        .into(),
    )
}

fn regular_slice(start: i64, count: i32) -> (Option<i32>, Dialogs) {
    let mut page = tl::types::messages::DialogsSlice {
        count,
        dialogs: vec![],
        messages: vec![],
        chats: vec![],
        users: vec![],
    };
    for id in start..start + 100 {
        let mut other = joined(id);
        other.access_hash = Some(1000 + id);
        page.dialogs.push(group_dialog(id));
        page.messages
            .push(raw_tl_message(7, 2_000_000_000 - id as i32, id));
        page.chats.push(other.into());
    }
    (None, page.into())
}

fn first_page_with_match(count: i32) -> (Option<i32>, Dialogs) {
    let (_, Dialogs::Slice(mut first)) = regular_slice(1000, count) else {
        unreachable!()
    };
    first.dialogs[0] = group_dialog(42);
    first.chats[0] = joined(42).into();
    first.messages.remove(0);
    (None, first.into())
}

async fn retained(
    groups: &[&str],
    tokens: u32,
    pages: Vec<(Option<i32>, Dialogs)>,
) -> (Fixture, JoinedListPages) {
    let script: JoinedListPages = Arc::new(std::sync::Mutex::new(pages.into()));
    let f = Fixture::with_options(
        groups,
        &[],
        tokens,
        // Neither the configured name nor the old per-ID fixture can prove a match.
        Some(json!({"supergroup:42":"missing_alias"})),
        DiscoveryOptions {
            joined_groups: true,
            ..Default::default()
        },
        |metadata| metadata.joined_list = Some(Arc::clone(&script)),
    )
    .await;
    (f, script)
}

fn request(f: &Fixture) -> Value {
    json!({"telegram_user_id":"101","session_binding":f.binding,"joined_groups_consent":"v1"})
}

async fn post(f: &Fixture, payload: &Value) -> Response {
    f.server
        .backend(MEMBERSHIPS)
        .json(payload)
        .send()
        .await
        .unwrap()
}

async fn list(f: &Fixture) -> Value {
    body(post(f, &request(f)).await).await
}

#[tokio::test]
async fn requires_backend_permission_even_with_fresh_consent() {
    let f = Fixture::cold(BOTH, &[(42, true)], 8).await;
    let response = post(&f, &request(&f)).await;
    assert_eq!(response.status(), 403);
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn reaches_the_eighth_page_and_archive_without_extra_target_reads() {
    let mut pages: Vec<_> = (0..7).map(|i| regular_slice(1000 + i * 100, 702)).collect();
    // Only an archived dialog can supply the first sorted pin.
    pages.push(terminal(&[43], &[42]));
    // Eight unfiltered SDK pages and two identity checks consume the entire budget.
    let (f, script) = retained(BOTH, 10, pages).await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
    assert!(script.lock().unwrap().is_empty());
    let lease = success(success(f.server.state.hosted()).recording_lease(&f.generation));
    assert!(lease.limiter().available_tokens() < 1.0);
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn confirms_absence_only_after_trustworthy_sdk_completion() {
    let (f, script) = retained(BOTH, 3, vec![terminal(&[], &[])]).await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"not_member","join_action":"manual"},
            {"group_ref":"supergroup:43","membership":"not_member","join_action":"manual"}
        ]})
    );
    assert!(script.lock().unwrap().is_empty());
    let (_, Dialogs::Dialogs(mut page)) = terminal(&[99], &[42]) else {
        unreachable!()
    };
    let tl::enums::Dialog::Dialog(pin) = &mut page.dialogs[1] else {
        unreachable!()
    };
    pin.pinned = true;
    let (f, script) = retained(BOTH, 3, vec![(None, page.into())]).await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"not_member","join_action":"manual"}
        ]})
    );
    assert!(script.lock().unwrap().is_empty());
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn a_short_sdk_slice_or_inconsistent_final_page_keeps_unseen_groups_unknown() {
    let truncated = tl::types::messages::DialogsSlice {
        count: 2,
        dialogs: vec![group_dialog(42)],
        chats: vec![joined(42).into()],
        messages: vec![],
        users: vec![],
    };
    for pages in [
        vec![(None, truncated.into())],
        // The first slice promised 102 dialogs, only 101 actually arrived.
        vec![regular_slice(1000, 102), terminal(&[42], &[])],
    ] {
        let (f, script) = retained(BOTH, 4, pages).await;
        assert_eq!(
            list(&f).await,
            json!({"status":"ok","complete":false,"groups":[
                {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
                {"group_ref":"supergroup:43","membership":"unavailable","reason":"inconclusive","join_action":"manual"}
            ]})
        );
        assert!(script.lock().unwrap().is_empty());
        assert_no_writes(&f).await;
    }
}

#[tokio::test]
async fn an_unusable_second_page_preserves_only_the_confirmed_match() {
    let not_modified = tl::types::messages::DialogsNotModified { count: 102 };
    let (f, script) = retained(
        BOTH,
        4,
        vec![first_page_with_match(102), (None, not_modified.into())],
    )
    .await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"},
            {"group_ref":"supergroup:43","membership":"unavailable","reason":"inconclusive","join_action":"manual"}
        ]})
    );
    assert!(script.lock().unwrap().is_empty());
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn a_conflicting_repeat_does_not_cancel_a_verified_match() {
    let (folder, Dialogs::Dialogs(mut archive)) = terminal(&[], &[42, 43]) else {
        unreachable!()
    };
    let tl::enums::Chat::Channel(changed) = &mut archive.chats[0] else {
        unreachable!()
    };
    changed.left = true;
    let (f, _) = retained(
        BOTH,
        4,
        vec![first_page_with_match(101), (folder, archive.into())],
    )
    .await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":false,"groups":[
            {"group_ref":"supergroup:42","membership":"unavailable","reason":"inconclusive","join_action":"manual"},
            {"group_ref":"supergroup:43","membership":"member","join_action":"none"}
        ]})
    );
}

#[tokio::test]
async fn restricts_results_to_the_registration_and_operator_ceiling() {
    let (f, _) = retained(
        &["supergroup:42", "supergroup:99"],
        4,
        vec![terminal(&[43, 99], &[42])],
    )
    .await;
    assert_eq!(
        list(&f).await,
        json!({"status":"ok","complete":true,"groups":[
            {"group_ref":"supergroup:42","membership":"member","join_action":"none"}
        ]})
    );
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn only_the_explicit_versioned_membership_request_can_read_the_list() {
    let (f, script) = retained(BOTH, 16, vec![terminal(&[42, 43], &[])]).await;
    for marker in [
        Value::Null,
        json!(true),
        json!(""),
        json!("v2"),
        json!("V1"),
        json!({"v1":true}),
        json!({"v1":null}),
    ] {
        let mut invalid = request(&f);
        invalid["joined_groups_consent"] = marker;
        assert_eq!(post(&f, &invalid).await.status(), 400);
    }
    assert_eq!(
        post(&f, &json!(["101", f.binding, "v1"])).await.status(),
        400
    );
    let duplicate = format!(
        r#"{{"telegram_user_id":"101","session_binding":"{}","joined_groups_consent":"v1","joined_groups_consent":"v1"}}"#,
        f.binding
    );
    let ambiguous = f
        .server
        .backend(MEMBERSHIPS)
        .header("content-type", "application/json")
        .body(duplicate);
    assert_eq!(ambiguous.send().await.unwrap().status(), 400);
    for key in [
        "group_refs",
        "username",
        "invite",
        "client_id",
        "membership_joined_groups",
    ] {
        let mut invalid = request(&f);
        invalid[key] = json!("extra");
        assert_eq!(post(&f, &invalid).await.status(), 400);
    }
    for path in [PATH, "group-memberships?joined_groups_consent=v1"] {
        let response = f
            .server
            .backend(path)
            .json(&request(&f))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    for header in ["Origin", "Cookie"] {
        let req = f.server.backend(MEMBERSHIPS).header(header, "browser");
        assert_eq!(req.json(&request(&f)).send().await.unwrap().status(), 401);
    }
    // Unmarked legacy requests still use the old fixture's unavailable evidence.
    assert_eq!(f.memberships().await["complete"], false);
    assert_eq!(f.check().await["status"], "unknown");
    assert_eq!(script.lock().unwrap().len(), 1);
    assert_eq!(list(&f).await["complete"], true);
    assert!(script.lock().unwrap().is_empty());
}

#[tokio::test]
async fn wrong_owner_or_binding_cannot_consume_pages() {
    let (f, script) = retained(BOTH, 8, vec![terminal(&[42], &[43])]).await;
    for invalid in [
        json!({"telegram_user_id":"202","session_binding":f.binding,"joined_groups_consent":"v1"}),
        json!({"telegram_user_id":"101","session_binding":fresh(),"joined_groups_consent":"v1"}),
        json!({"telegram_user_id":"101","joined_groups_consent":"v1"}),
    ] {
        assert_eq!(body(post(&f, &invalid).await).await, no_connection());
    }
    let other = f
        .server
        .http
        .post(format!("{}/v1/telegram/{MEMBERSHIPS}", f.server.url))
        .basic_auth("other", Some(OTHER));
    assert_eq!(other.json(&request(&f)).send().await.unwrap().status(), 403);
    f.owner.store(202, Ordering::SeqCst);
    assert_eq!(list(&f).await, no_connection());
    assert_eq!(script.lock().unwrap().len(), 1);
    assert_no_writes(&f).await;
}

#[tokio::test]
async fn retained_account_revalidation_discards_in_flight_membership() {
    for change in ["identity", "revocation", "replacement"] {
        let (f, _) = retained(BOTH, 8, vec![terminal(&[42], &[43])]).await;
        f.gate.arm();
        let pending = tokio::spawn(f.server.backend(MEMBERSHIPS).json(&request(&f)).send());
        tokio::time::timeout(Duration::from_secs(2), f.gate.entered.notified())
            .await
            .expect("joined-list page");
        let hosted = success(f.server.state.hosted());
        match change {
            "identity" => f.owner.store(202, Ordering::SeqCst),
            "revocation" => assert!(!success(
                tokens::session_status(hosted, "app", "101", &f.binding, async |_, _, _| Ok(false))
                    .await
            )),
            _ => {
                let _lock = hosted
                    .transition
                    .try_lock()
                    .expect("no transition guard across Telegram reads");
                hosted
                    .store
                    .retire(DIRECT_ISSUER, "101", unix_now().unwrap())
                    .await
                    .unwrap();
                connect(hosted).await;
            }
        }
        f.gate.release.notify_one();
        assert_eq!(
            body(pending.await.unwrap().unwrap()).await,
            no_connection(),
            "{change}"
        );
        assert_no_writes(&f).await;
    }
}

#[tokio::test]
async fn a_rate_limit_before_or_during_the_walk_withholds_all_rows() {
    for (budget, remaining) in [(1, 2), (3, 1)] {
        let (f, script) = retained(
            BOTH,
            budget,
            vec![regular_slice(1000, 102), terminal(&[42], &[43])],
        )
        .await;
        let response = post(&f, &request(&f)).await;
        assert_eq!(response.status(), 429);
        let retry = response.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(retry > 0);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error":{"code":"rate_limited","retry_after_seconds":retry}})
        );
        assert_eq!(script.lock().unwrap().len(), remaining);
        assert_no_writes(&f).await;
    }
}
