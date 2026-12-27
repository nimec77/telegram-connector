use super::*;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_798_329_600;
const OWNER: Owner<'static> = Owner {
    issuer: "issuer",
    subject: "owner",
    client: "writer",
};
const KEY: &str = "fixture-secret-0123456789abcdef-0123456789abcdef";

async fn open(path: &Path, now: u64) -> GroupSendStore {
    let accounts = Arc::new(AccountStore::open(path).await.expect("private store"));
    let mut store = GroupSendStore::try_new(accounts, KEY.into(), 2, 3).expect("ledger");
    store.test_now = Some(AtomicU64::new(now));
    store.recover_and_prune(true).await.expect("recover");
    store
}

fn set_now(store: &GroupSendStore, now: u64) {
    store
        .test_now
        .as_ref()
        .unwrap()
        .store(now, Ordering::Relaxed);
}

fn request(timestamp: u64) -> GroupSendRequest {
    GroupSendRequest {
        operation_id: format!("{timestamp}-6b8238aa3af34bbf9b04a1fa5851343c"),
        expected_generation: "first-link".into(),
        expected_revision: 3,
        expected_telegram_user_id: "101".into(),
        group_ref: "supergroup:42".into(),
        reply_to_message_id: Some(812),
        text: "private draft sent verbatim   ".into(),
    }
}

fn sent(req: &GroupSendRequest) -> Outcome {
    Outcome::Sent(GroupSendReceipt {
        operation_id: req.operation_id.clone(),
        delivery: "sent".into(),
        group_ref: req.group_ref.clone(),
        message_id: 813,
        reply_to_message_id: req.reply_to_message_id,
        date: "2026-12-27T00:00:01Z".into(),
    })
}

async fn lookup(store: &GroupSendStore, req: &GroupSendRequest) -> Result<Outcome, StoreError> {
    let (group, outcome) = store
        .lookup(OWNER, &req.expected_generation, &req.operation_id)
        .await?;
    assert_eq!(group, req.group_ref);
    Ok(outcome)
}

#[tokio::test]
async fn group_send_duplicate_reserves_once() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    let req = request(NOW);
    let (left, right) = tokio::join!(
        store.reserve(OWNER, &req, || Ok(())),
        store.reserve(OWNER, &req, || Ok(()))
    );
    assert!(matches!(
        (left, right),
        (
            Ok(Reservation::New(())),
            Ok(Reservation::Existing(Outcome::Pending))
        ) | (
            Ok(Reservation::Existing(Outcome::Pending)),
            Ok(Reservation::New(()))
        )
    ));
    assert_eq!(lookup(&store, &req).await.unwrap(), Outcome::Pending);
    for other in [
        Owner {
            subject: "other",
            ..OWNER
        },
        Owner {
            issuer: "other",
            ..OWNER
        },
        Owner {
            client: "other",
            ..OWNER
        },
    ] {
        assert!(matches!(
            store
                .lookup(other, &req.expected_generation, &req.operation_id)
                .await,
            Err(StoreError::Missing)
        ));
        assert_eq!(
            store.mark_dispatching(other, &req).await,
            Err(StoreError::Conflict)
        );
    }
    for changed in [
        GroupSendRequest {
            text: req.text.trim().into(),
            ..request(NOW)
        },
        GroupSendRequest {
            expected_revision: 4,
            ..request(NOW)
        },
        GroupSendRequest {
            expected_generation: "relinked".into(),
            ..request(NOW)
        },
        GroupSendRequest {
            expected_telegram_user_id: "102".into(),
            ..request(NOW)
        },
        GroupSendRequest {
            group_ref: "supergroup:43".into(),
            ..request(NOW)
        },
        GroupSendRequest {
            reply_to_message_id: None,
            ..request(NOW)
        },
    ] {
        assert!(matches!(
            store.reserve(OWNER, &changed, || Ok(())).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            store.mark_dispatching(OWNER, &changed).await,
            Err(StoreError::Conflict)
        );
    }
    assert!(matches!(
        store.lookup(OWNER, "relinked", &req.operation_id).await,
        Err(StoreError::Missing)
    ));
    assert_eq!(
        store.finish(OWNER, &req, &sent(&req)).await,
        Err(StoreError::Conflict)
    );
    store.mark_dispatching(OWNER, &req).await.unwrap();
    assert_eq!(
        store.mark_dispatching(OWNER, &req).await,
        Err(StoreError::Conflict)
    );
    store.finish(OWNER, &req, &sent(&req)).await.unwrap();
    assert_eq!(
        store.finish(OWNER, &req, &Outcome::Unknown).await,
        Err(StoreError::Conflict)
    );
    drop(store);
    let bytes = std::fs::read(root.path().join("accounts.db")).expect("account file");
    for secret in [KEY, &req.text] {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
    }
}

#[tokio::test]
async fn group_send_restart_never_redispatches() {
    for (marked, completed) in [(false, false), (true, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let store = open(root.path(), NOW).await;
        let req = request(NOW);
        assert!(matches!(
            store.reserve(OWNER, &req, || Ok(())).await,
            Ok(Reservation::New(()))
        ));
        if marked {
            store.mark_dispatching(OWNER, &req).await.unwrap();
        }
        if completed {
            store.finish(OWNER, &req, &sent(&req)).await.unwrap();
        }
        drop(store);
        let store = open(root.path(), NOW + 121).await;
        let recovered = lookup(&store, &req).await.unwrap();
        if completed {
            assert_eq!(recovered, sent(&req));
        } else if marked {
            assert_eq!(recovered, Outcome::Unknown);
        } else {
            assert!(matches!(recovered, Outcome::NotSent { .. }));
        }
        assert!(
            matches!(store.reserve(OWNER, &req, ||Ok(())).await, Ok(Reservation::Existing(outcome)) if outcome == recovered)
        );
        assert_eq!(
            store.mark_dispatching(OWNER, &req).await,
            Err(StoreError::Conflict)
        );
    }
}

#[tokio::test]
async fn group_send_freshness_retention_and_clock_regression() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    let req = request(NOW - 120);
    for timestamp in [NOW - 121, NOW + 31] {
        assert!(matches!(
            store.reserve(OWNER, &request(timestamp), || Ok(())).await,
            Err(StoreError::Invalid)
        ));
    }
    for invalid in [
        req.operation_id.to_uppercase(),
        format!("0{}", req.operation_id),
        format!("+{}", req.operation_id),
        req.operation_id[1..30].to_owned(),
        "18446744073709551616-6b8238aa3af34bbf9b04a1fa5851343c".to_owned(),
    ] {
        assert!(!valid_operation_id(&invalid));
    }
    store.reserve(OWNER, &req, || Ok(())).await.unwrap();
    store
        .reserve(OWNER, &request(NOW + 30), || Ok(()))
        .await
        .unwrap();
    store.mark_dispatching(OWNER, &req).await.unwrap();
    store.finish(OWNER, &req, &sent(&req)).await.unwrap();
    set_now(&store, NOW + 86_399);
    store.recover_and_prune(false).await.unwrap();
    assert_eq!(lookup(&store, &req).await.unwrap(), sent(&req));
    set_now(&store, NOW + 86_400);
    assert_eq!(lookup(&store, &req).await, Err(StoreError::Missing));
    store.recover_and_prune(false).await.unwrap();
    assert!(matches!(
        store.reserve(OWNER, &req, || Ok(())).await,
        Err(StoreError::Invalid)
    ));
    drop(store);
    let store = open(root.path(), NOW + 86_400).await;
    set_now(&store, NOW);
    assert!(matches!(
        store.reserve(OWNER, &req, || Ok(())).await,
        Err(StoreError::Unavailable)
    ));
    assert_eq!(
        store.recover_and_prune(false).await,
        Err(StoreError::Unavailable)
    );
}

#[tokio::test]
async fn group_send_capacity_and_maintenance_do_not_displace_live_evidence() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    let req = request(NOW);
    let second = request(NOW + 1);
    store.reserve(OWNER, &req, || Ok(())).await.unwrap();
    store.mark_dispatching(OWNER, &req).await.unwrap();
    store.reserve(OWNER, &second, || Ok(())).await.unwrap();
    let mut other = request(NOW + 2);
    assert!(matches!(
        store.reserve(OWNER, &other, || Ok(())).await,
        Err(StoreError::Full)
    ));
    other.expected_generation = "other".into();
    store.reserve(OWNER, &other, || Ok(())).await.unwrap();
    other.operation_id = request(NOW + 3).operation_id;
    assert!(matches!(
        store.reserve(OWNER, &other, || Ok(())).await,
        Err(StoreError::Full)
    ));
    set_now(&store, NOW + 150);
    store.recover_and_prune(false).await.unwrap();
    assert_eq!(lookup(&store, &req).await.unwrap(), Outcome::Pending);
    assert_eq!(lookup(&store, &second).await.unwrap(), Outcome::Pending);
    assert!(matches!(
        store.reserve(OWNER, &req, || Ok(())).await,
        Ok(Reservation::Existing(Outcome::Pending))
    ));
    set_now(&store, NOW + 151);
    store.recover_and_prune(false).await.unwrap();
    assert_eq!(lookup(&store, &req).await.unwrap(), Outcome::Unknown);
    assert!(matches!(
        lookup(&store, &second).await,
        Ok(Outcome::NotSent { .. })
    ));
    assert_eq!(
        store.mark_dispatching(OWNER, &second).await,
        Err(StoreError::Conflict)
    );
}

#[tokio::test]
async fn group_send_rejects_missing_or_changed_key_and_failed_commit() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    assert!(GroupSendStore::try_new(Arc::clone(&store.accounts), "".into(), 1, 2).is_err());
    let req = request(NOW);
    store.reserve(OWNER, &req, || Ok(())).await.unwrap();
    store
        .accounts
        .db
        .lock()
        .await
        .execute_batch(
            "CREATE TRIGGER fail_marker BEFORE UPDATE ON group_send_operations
         BEGIN SELECT RAISE(ABORT, 'unavailable'); END;",
        )
        .await
        .unwrap();
    assert_eq!(
        store.mark_dispatching(OWNER, &req).await,
        Err(StoreError::Unavailable)
    );
    store
        .accounts
        .db
        .lock()
        .await
        .execute_batch("DROP TRIGGER fail_marker;")
        .await
        .unwrap();
    drop(store);
    let accounts = Arc::new(AccountStore::open(root.path()).await.unwrap());
    let mut changed = GroupSendStore::try_new(accounts, "x".repeat(32).into(), 1, 2).unwrap();
    changed.test_now = Some(AtomicU64::new(NOW));
    assert_eq!(
        changed.recover_and_prune(true).await,
        Err(StoreError::Unavailable)
    );
}

#[tokio::test]
async fn group_send_failed_finalization_recovers_as_unknown() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    let req = request(NOW);
    store.reserve(OWNER, &req, || Ok(())).await.unwrap();
    store.mark_dispatching(OWNER, &req).await.unwrap();
    store
        .accounts
        .db
        .lock()
        .await
        .execute_batch(
            "CREATE TEMP TRIGGER fail_finish BEFORE UPDATE ON group_send_operations
         BEGIN SELECT RAISE(ABORT, 'unavailable'); END;",
        )
        .await
        .unwrap();
    assert_eq!(
        store.finish(OWNER, &req, &sent(&req)).await,
        Err(StoreError::Unavailable)
    );
    drop(store);
    let store = open(root.path(), NOW + 1).await;
    assert_eq!(lookup(&store, &req).await.unwrap(), Outcome::Unknown);
    assert!(matches!(
        store.reserve(OWNER, &req, || Ok(())).await,
        Ok(Reservation::Existing(Outcome::Unknown))
    ));
}

#[tokio::test]
async fn group_send_prunes_at_most_five_hundred_per_pass() {
    let root = tempfile::tempdir().unwrap();
    let store = open(root.path(), NOW).await;
    let req = request(NOW);
    store.reserve(OWNER, &req, || Ok(())).await.unwrap();
    store.accounts.db.lock().await.execute(
        "WITH RECURSIVE expired(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM expired WHERE n<501)
         INSERT INTO group_send_operations
         (issuer, subject, client, operation_id, generation, group_ref, fingerprint, reserved_at, state, outcome, expires_at)
         SELECT 'issuer', 'owner', 'writer', 'expired-' || n, 'old', 'supergroup:42', zeroblob(32),
                1, 'terminal', '\"Unknown\"', 86401 FROM expired",
        (),
    ).await.unwrap();
    for remaining in [1_i64, 0] {
        store.recover_and_prune(false).await.unwrap();
        assert_eq!(lookup(&store, &req).await.unwrap(), Outcome::Pending);
        let db = store.accounts.db.lock().await;
        let mut rows = db
            .query(
                "SELECT count(*) FROM group_send_operations WHERE expires_at IS NOT NULL",
                (),
            )
            .await
            .unwrap();
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            remaining
        );
    }
}
