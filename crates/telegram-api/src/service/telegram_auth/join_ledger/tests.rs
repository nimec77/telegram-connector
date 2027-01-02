use super::*;
use crate::service::HostedConfig;
use std::path::Path;
use std::sync::Arc;

const A: &str = "supergroup:42";
const B: &str = "supergroup:43";

fn success<T>(result: Result<T, ApiError>) -> T {
    result.unwrap_or_else(|err| panic!("unexpected error {:?}", err.0))
}

fn fails<T>(result: Result<T, ApiError>, code: ErrorCode) {
    assert_eq!(result.err().expect("expected failure").0, code);
}

async fn open(root: &Path) -> Arc<Hosted> {
    // Ledger recovery must also run when the operator has disabled joining.
    let config: HostedConfig = serde_json::from_value(serde_json::json!({
        "data_root":root, "telegram":{"api_id":1, "api_hash":"fixture"},
        "registered_clients":["one","two"]
    }))
    .expect("offline fixture");
    success(Hosted::open_direct(config).await)
}

fn spec(id: u64, groups: &[&str]) -> Spec {
    Spec {
        client: "one".into(),
        subject: "101".into(),
        generation: "a".repeat(32),
        operation_id: format!("{}-{id:032x}", crate::identity::unix_now().expect("clock")),
        binding: vec![1; 32],
        policy: vec![2; 32],
        fingerprint: vec![3; 32],
        groups: groups.iter().map(|g| (*g).into()).collect(),
    }
}

async fn approved(hosted: &Hosted, spec: &Spec) {
    let snapshot = success(create(hosted, spec).await);
    assert_eq!(snapshot.state, State::Awaiting);
    success(decide(hosted, spec, true).await);
}

#[tokio::test]
async fn reservation_is_one_use_and_exactly_scoped() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    for bad in [&[][..], &[A, A], &["chat:42"], &["supergroup:042"]] {
        fails(create(&h, &spec(1, bad)).await, ErrorCode::InvalidRequest);
    }
    let original = spec(1, &[B, A]);
    let (r1, r2) = tokio::join!(create(&h, &original), create(&h, &original));
    assert_ne!(r1.is_ok(), r2.is_ok());
    assert_eq!(
        r1.err().or(r2.err()).expect("one conflict").0,
        ErrorCode::Conflict
    );
    let status = Spec {
        groups: vec![],
        fingerprint: vec![],
        ..original.clone()
    };
    assert_eq!(
        success(load(&h, &status).await).targets,
        vec![
            (B.into(), Outcome::NotAttempted),
            (A.into(), Outcome::NotAttempted)
        ]
    );
    for changed in [
        Spec {
            groups: vec![A.into(), B.into()],
            ..original.clone()
        },
        Spec {
            client: "two".into(),
            ..original.clone()
        },
        Spec {
            subject: "102".into(),
            ..original.clone()
        },
        Spec {
            generation: "b".repeat(32),
            ..original.clone()
        },
        Spec {
            binding: vec![7; 32],
            ..original.clone()
        },
        Spec {
            policy: vec![8; 32],
            ..original.clone()
        },
        Spec {
            fingerprint: vec![9; 32],
            ..original.clone()
        },
    ] {
        fails(create(&h, &changed).await, ErrorCode::Conflict);
        fails(load(&h, &changed).await, ErrorCode::UnavailableResource);
        assert!(decide(&h, &changed, true).await.is_err());
    }
    assert!(decide(&h, &status, true).await.is_err());
    fails(dispatch(&h, &original, A).await, ErrorCode::Conflict);
    success(decide(&h, &original, false).await);
    fails(decide(&h, &original, true).await, ErrorCode::Conflict);
    assert_eq!(success(load(&h, &original).await).state, State::Declined);
    fails(create(&h, &original).await, ErrorCode::Conflict);
    success(create(&h, &spec(2, &[A])).await);
}

#[tokio::test]
async fn restart_closes_open_intents_and_blocks_unresolved_groups_across_relinks() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let awaiting = spec(1, &["supergroup:44"]);
    let reserved = spec(2, &["supergroup:45"]);
    let active = spec(3, &[A, B]);
    success(create(&h, &awaiting).await);
    approved(&h, &reserved).await;
    approved(&h, &active).await;
    fails(decide(&h, &active, true).await, ErrorCode::Conflict);
    fails(
        dispatch(&h, &active, "supergroup:44").await,
        ErrorCode::Conflict,
    );
    let (one, two) = tokio::join!(dispatch(&h, &active, A), dispatch(&h, &active, A));
    assert_eq!(usize::from(one.is_ok()) + usize::from(two.is_ok()), 1);
    fails(create(&h, &spec(4, &[B])).await, ErrorCode::Conflict);
    drop(h);
    let h = open(root.path()).await;
    assert_eq!(success(load(&h, &awaiting).await).state, State::Expired);
    fails(decide(&h, &awaiting, true).await, ErrorCode::Conflict);
    assert_eq!(success(load(&h, &reserved).await).state, State::Finished);
    fails(
        dispatch(&h, &reserved, "supergroup:45").await,
        ErrorCode::Conflict,
    );
    let final_state = success(load(&h, &active).await);
    assert_eq!(final_state.state, State::Finished);
    assert_eq!(
        final_state.targets,
        vec![
            (A.into(), Outcome::DeliveryUnknown),
            (B.into(), Outcome::NotAttempted)
        ]
    );
    let fresh = Spec {
        client: "two".into(),
        generation: "b".repeat(32),
        ..spec(5, &[A])
    };
    fails(create(&h, &fresh).await, ErrorCode::Conflict);
    success(create(&h, &spec(6, &[B])).await);
    success(
        create(
            &h,
            &Spec {
                subject: "102".into(),
                ..spec(7, &[A])
            },
        )
        .await,
    );
    fails(
        record(&h, &active, A, Outcome::Refused).await,
        ErrorCode::Conflict,
    );
    success(record(&h, &active, A, Outcome::Joined).await);
    success(create(&h, &fresh).await);
}

#[tokio::test]
async fn only_positive_evidence_can_resolve_pending_approval() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let first = spec(1, &[A, B]);
    approved(&h, &first).await;
    fails(
        record(&h, &first, A, Outcome::Joined).await,
        ErrorCode::Conflict,
    );
    success(dispatch(&h, &first, A).await);
    success(record(&h, &first, A, Outcome::PendingApproval).await);
    success(record(&h, &first, B, Outcome::AlreadyMember).await);
    fails(dispatch(&h, &first, B).await, ErrorCode::Conflict);
    success(finish(&h, &first).await);
    drop(h);
    let h = open(root.path()).await;
    let status = Spec {
        groups: vec![],
        fingerprint: vec![],
        ..first.clone()
    };
    let second = spec(2, &[A]);
    for negative in [
        Outcome::NotAttempted,
        Outcome::Unavailable,
        Outcome::Refused,
        Outcome::ManualRequired,
    ] {
        assert!(record(&h, &status, A, negative).await.is_err());
        assert!(record(&h, &first, A, negative).await.is_err());
    }
    fails(create(&h, &second).await, ErrorCode::Conflict);
    assert_eq!(
        success(load(&h, &status).await).targets,
        vec![
            (A.into(), Outcome::PendingApproval),
            (B.into(), Outcome::AlreadyMember)
        ]
    );
    success(record(&h, &status, A, Outcome::Joined).await);
    success(create(&h, &second).await);
    fails(
        record(&h, &first, A, Outcome::DeliveryUnknown).await,
        ErrorCode::Conflict,
    );
}

#[tokio::test]
async fn flood_wait_outlives_restart_and_cannot_be_shortened_or_bypassed() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let op = spec(1, &[A, B]);
    approved(&h, &op).await;
    success(dispatch(&h, &op, A).await);
    success(record_flood(&h, &op, A, 600).await);
    fails(dispatch(&h, &op, B).await, ErrorCode::RateLimited);
    success(finish(&h, &op).await);
    drop(h);
    let h = open(root.path()).await;
    success(flood(&h, &op.subject, 1).await);
    let limited = cooldown(&h, &op.subject).await.expect_err("persisted wait");
    assert_eq!(limited.0, ErrorCode::RateLimited);
    assert!(limited.retry_after().is_some_and(|s| s > 1 && s <= 600));
    success(cooldown(&h, "102").await);
    fails(create(&h, &spec(2, &[B])).await, ErrorCode::RateLimited);
    assert_eq!(
        success(load(&h, &op).await).targets,
        vec![
            (A.into(), Outcome::RateLimited),
            (B.into(), Outcome::NotAttempted)
        ]
    );
}

fn at(id: u64, now: u64, groups: &[&str]) -> Spec {
    Spec {
        operation_id: format!("{now}-{id:032x}"),
        ..spec(id, groups)
    }
}

#[tokio::test]
async fn stale_unsubmitted_operations_age_out_without_status_polling() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let now = crate::identity::unix_now().expect("clock");
    let old = now - 90_000;
    let approval = at(1, old, &[A]);
    let uncertain = at(2, old, &[B]);
    let never_opened = at(3, old, &["supergroup:44"]);
    let db = h.store.db.lock().await;
    let (tx, _) = storage::begin(&db).await.expect("transaction");
    for request in [&approval, &uncertain, &never_opened] {
        let mut entry = Entry::new(request, old);
        if request.groups != never_opened.groups {
            success(entry.apply(Action::Decide(true), false, old));
        }
        if request.groups == uncertain.groups {
            success(entry.apply(Action::Dispatch(B), false, old));
        }
        storage::save(&tx, &entry)
            .await
            .expect("seed past operation");
    }
    storage::commit(tx).await.expect("commit");
    drop(db);
    fails(load(&h, &approval).await, ErrorCode::UnavailableResource);
    fails(
        load(&h, &never_opened).await,
        ErrorCode::UnavailableResource,
    );
    fails(create(&h, &spec(4, &[B])).await, ErrorCode::Conflict);
    success(create(&h, &spec(5, &[A])).await);
    assert_eq!(
        success(load(&h, &uncertain).await).targets[0].1,
        Outcome::DeliveryUnknown
    );
    fails(create(&h, &never_opened).await, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn expired_decisions_and_future_requests_cannot_reach_dispatch() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let now = crate::identity::unix_now().expect("clock");
    for time in [now - 121, now + 180] {
        fails(
            create(&h, &at(1, time, &[A])).await,
            ErrorCode::InvalidRequest,
        );
    }
    let old = now - 300;
    let awaiting = at(2, old, &[A]);
    let approved = at(3, old, &[B]);
    let db = h.store.db.lock().await;
    let (tx, _) = storage::begin(&db).await.expect("transaction");
    let mut untouched = Entry::new(&approved, old);
    success(untouched.apply(Action::Decide(true), false, old));
    storage::save(&tx, &untouched).await.expect("approved");
    storage::save(&tx, &Entry::new(&awaiting, old))
        .await
        .expect("awaiting");
    storage::commit(tx).await.expect("commit");
    drop(db);
    fails(decide(&h, &awaiting, true).await, ErrorCode::Conflict);
    fails(dispatch(&h, &approved, B).await, ErrorCode::Conflict);
    assert_eq!(success(load(&h, &awaiting).await).state, State::Expired);
    let snapshot = success(load(&h, &approved).await);
    assert_eq!(snapshot.state, State::Finished);
    assert_eq!(snapshot.targets[0].1, Outcome::NotAttempted);
    success(create(&h, &spec(4, &[A, B])).await);
}

#[tokio::test]
async fn cancellation_preserves_completed_and_uncertain_targets_without_requeue() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let op = spec(1, &[A, B, "supergroup:44"]);
    success(create(&h, &op).await);
    let (first, second) = tokio::join!(decide(&h, &op, true), decide(&h, &op, true));
    assert_ne!(first.is_ok(), second.is_ok());
    success(dispatch(&h, &op, A).await);
    success(record(&h, &op, A, Outcome::Joined).await);
    success(dispatch(&h, &op, B).await);
    // Simulate task loss after a terminal update, before SQLite commit.
    let db = h.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await.expect("transaction");
    let mut entry = success(storage::lookup(&tx, &op, now).await);
    success(entry.apply(Action::Record(B, Outcome::Refused, None), false, now));
    storage::save(&tx, &entry).await.expect("stage");
    drop(tx);
    drop(db);
    success(finish(&h, &op).await);
    fails(
        dispatch(&h, &op, "supergroup:44").await,
        ErrorCode::Conflict,
    );
    drop(h);
    let h = open(root.path()).await;
    assert_eq!(
        success(load(&h, &op).await).targets,
        vec![
            (A.into(), Outcome::Joined),
            (B.into(), Outcome::DeliveryUnknown),
            ("supergroup:44".into(), Outcome::NotAttempted)
        ]
    );
    fails(create(&h, &spec(2, &[B])).await, ErrorCode::Conflict);
}

#[tokio::test]
async fn partial_restore_clock_rollback_or_changed_evidence_refuses_restart() {
    for damage in [
        "UPDATE join_meta SET clock_floor=9223372036854775807",
        "UPDATE join_operations SET retain_until=1",
        "UPDATE join_operations SET checksum=zeroblob(32)",
        "UPDATE join_operations SET evidence=replace(evidence,'pending_approval','unavailable')",
        "DELETE FROM join_operations",
    ] {
        let root = tempfile::tempdir().expect("root");
        let h = open(root.path()).await;
        let op = spec(1, &[A]);
        approved(&h, &op).await;
        success(dispatch(&h, &op, A).await);
        success(record(&h, &op, A, Outcome::PendingApproval).await);
        success(finish(&h, &op).await);
        h.store
            .db
            .lock()
            .await
            .execute_batch(damage)
            .await
            .expect("damage fixture");
        drop(h);
        assert!(
            matches!(
                crate::service::storage::AccountStore::open_direct(root.path()).await,
                Err(crate::service::storage::StorageError::Unavailable)
            ),
            "accepted {damage}"
        );
    }
}

#[tokio::test]
async fn capacity_is_shared_across_clients_and_never_evicts_uncertain_targets() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let op = spec(1, &[A]);
    approved(&h, &op).await;
    success(dispatch(&h, &op, A).await);
    success(finish(&h, &op).await);
    let db = h.store.db.lock().await;
    let (tx, now) = storage::begin(&db).await.expect("transaction");
    for n in 2..=128 {
        let mut entry = Entry::new(&at(n, now, &[B]), now);
        success(entry.apply(Action::Decide(false), false, now));
        storage::save(&tx, &entry).await.expect("declined intent");
    }
    storage::commit(tx).await.expect("commit");
    drop(db);
    let other = Spec {
        client: "two".into(),
        generation: "b".repeat(32),
        ..spec(129, &[B])
    };
    fails(create(&h, &other).await, ErrorCode::RateLimited);
    fails(create(&h, &spec(130, &[A])).await, ErrorCode::Conflict);
    success(
        create(
            &h,
            &Spec {
                subject: "102".into(),
                ..other
            },
        )
        .await,
    );
    let snapshot = success(load(&h, &op).await);
    assert_eq!(snapshot.targets, vec![(A.into(), Outcome::DeliveryUnknown)]);
}

#[tokio::test]
async fn long_wait_keeps_owner_receipts_through_recovery_without_reviving_expired_rows() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let first = spec(1, &[A, B]);
    let other = Spec {
        client: "two".into(),
        ..spec(2, &["supergroup:44"])
    };
    let foreign = Spec {
        subject: "102".into(),
        ..spec(3, &[A])
    };
    let unresolved = spec(4, &["supergroup:45"]);
    let waiting = spec(5, &["supergroup:46"]);
    for request in [&other, &foreign] {
        approved(&h, request).await;
        success(finish(&h, request).await);
    }
    approved(&h, &unresolved).await;
    success(dispatch(&h, &unresolved, "supergroup:45").await);
    success(finish(&h, &unresolved).await);
    success(create(&h, &waiting).await);
    approved(&h, &first).await;
    success(dispatch(&h, &first, A).await);
    success(record(&h, &first, A, Outcome::Joined).await);
    success(dispatch(&h, &first, B).await);

    let start = crate::identity::unix_now().expect("clock");
    let expired = at(6, start - 100_000, &["supergroup:47"]);
    let db = h.store.db.lock().await;
    let (tx, _) = storage::begin(&db).await.expect("transaction");
    storage::save(&tx, &Entry::new(&expired, start - 100_000))
        .await
        .expect("old intent");
    storage::commit(tx).await.expect("commit");
    drop(db);

    success(record_flood(&h, &first, B, 120_000).await);
    success(finish(&h, &first).await);
    fails(cooldown(&h, &first.subject).await, ErrorCode::RateLimited);
    fails(load(&h, &expired).await, ErrorCode::UnavailableResource);
    let db = h.store.db.lock().await;
    let future = start + 120_000 + 86_399;
    let partial = success(storage::lookup(&db, &first, future).await);
    assert_eq!(
        partial.snapshot.targets,
        vec![
            (A.into(), Outcome::Joined),
            (B.into(), Outcome::RateLimited)
        ]
    );
    success(storage::lookup(&db, &other, future).await);
    fails(
        storage::lookup(&db, &foreign, future).await,
        ErrorCode::UnavailableResource,
    );
    drop(db);
    success(flood(&h, &first.subject, 150_000).await);
    success(flood(&h, &first.subject, 1).await);
    drop(h);
    let h = open(root.path()).await;
    let db = h.store.db.lock().await;
    for request in [&first, &other, &waiting] {
        success(storage::lookup(&db, request, start + 150_000 + 86_399).await);
    }
    let unknown = success(storage::lookup(&db, &unresolved, start + 1_000_000).await);
    assert_eq!(unknown.snapshot.targets[0].1, Outcome::DeliveryUnknown);
    fails(
        storage::lookup(&db, &expired, start).await,
        ErrorCode::UnavailableResource,
    );
}

#[tokio::test]
async fn only_proven_non_submission_finishes_without_an_unknown_dispatch() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let op = spec(1, &[A, B, "supergroup:44"]);
    approved(&h, &op).await;
    success(dispatch(&h, &op, A).await);
    success(record(&h, &op, A, Outcome::PendingApproval).await);
    success(dispatch(&h, &op, B).await);
    success(record(&h, &op, B, Outcome::DeliveryUnknown).await);
    success(dispatch(&h, &op, "supergroup:44").await);
    success(finish_unsubmitted(&h, &op, "supergroup:44").await);
    let receipt = success(load(&h, &op).await);
    assert_eq!(receipt.state, State::Finished);
    assert_eq!(
        receipt.targets,
        vec![
            (A.into(), Outcome::PendingApproval),
            (B.into(), Outcome::DeliveryUnknown),
            ("supergroup:44".into(), Outcome::NotAttempted)
        ]
    );
    fails(
        dispatch(&h, &op, "supergroup:44").await,
        ErrorCode::Conflict,
    );
    fails(
        finish_unsubmitted(&h, &op, "supergroup:44").await,
        ErrorCode::Conflict,
    );
    for group in [A, B] {
        fails(create(&h, &spec(2, &[group])).await, ErrorCode::Conflict);
    }
    let next = spec(3, &["supergroup:44"]);
    approved(&h, &next).await;
    success(finish_unsubmitted(&h, &next, "supergroup:44").await);
    fails(
        dispatch(&h, &next, "supergroup:44").await,
        ErrorCode::Conflict,
    );
}

#[tokio::test]
async fn wrong_target_or_status_only_cannot_clear_a_dispatch_marker() {
    let root = tempfile::tempdir().expect("root");
    let h = open(root.path()).await;
    let op = spec(1, &[A, B]);
    approved(&h, &op).await;
    success(dispatch(&h, &op, A).await);
    let status = Spec {
        groups: vec![],
        fingerprint: vec![],
        ..op.clone()
    };
    fails(
        finish_unsubmitted(&h, &status, A).await,
        ErrorCode::Conflict,
    );
    fails(finish_unsubmitted(&h, &op, B).await, ErrorCode::Conflict);
    fails(
        finish_unsubmitted(&h, &op, "supergroup:44").await,
        ErrorCode::Conflict,
    );
    success(finish(&h, &op).await);
    assert_eq!(
        success(load(&h, &op).await).targets[0].1,
        Outcome::DeliveryUnknown
    );
}
