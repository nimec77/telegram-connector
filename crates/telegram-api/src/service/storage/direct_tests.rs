use super::*;
use crate::contracts::ReplaceGroupSendGrant;
use crate::service::telegram_auth::store::DIRECT_ISSUER;

#[tokio::test]
async fn oidc_rejects_native_marker_before_recovering_or_upgrading_a_reader() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_config(root.path(), false)
        .await
        .expect("reader");
    let old = store
        .start("issuer", "owner")
        .await
        .expect("pending challenge");
    fs::write(old.session_file(), b"pending").expect("session");
    drop(store);

    fs::write(root.path().join("telegram-direct.v1"), []).expect("marker in mixed root");
    assert!(matches!(
        AccountStore::open(root.path()).await,
        Err(StorageError::Unavailable)
    ));
    assert!(old.session_file().exists());
    let db = Builder::new_local(root.path().join("accounts.db"))
        .build()
        .await
        .unwrap()
        .connect()
        .unwrap();
    let mut rows = db.query("PRAGMA user_version", ()).await.unwrap();
    assert_eq!(
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
        3
    );
}

#[tokio::test]
async fn native_root_refuses_oidc_state() {
    for writer in [false, true] {
        let root = tempfile::tempdir().expect("private root");
        let oidc = AccountStore::open_config(root.path(), writer)
            .await
            .expect("legacy account store");
        let generation = oidc
            .start("issuer", "101")
            .await
            .expect("legacy generation");
        oidc.activate(&generation, 101).await.expect("legacy login");
        let abandoned = oidc.start("issuer", "102").await.expect("stale login");
        fs::write(abandoned.session_file(), b"stale").expect("session");
        drop(oidc);

        let metadata = root.path().join("accounts.db");
        let before = fs::read(&metadata).expect("before");
        assert!(matches!(
            AccountStore::open_direct(root.path()).await,
            Err(StorageError::Unavailable)
        ));
        assert_eq!(fs::read(&metadata).expect("after"), before);
        assert!(!root.path().join("telegram-direct.v1").exists());
        assert!(abandoned.session_file().exists());
        let oidc = AccountStore::open_config(root.path(), writer)
            .await
            .expect("legacy restart");
        assert!(oidc.active("issuer", "101").await.unwrap().as_ref() == Some(&generation));
        assert!(!abandoned.session_file().exists());
    }
}

#[tokio::test]
async fn fresh_native_root_refuses_unrelated_files_and_recovers_only_its_schema() {
    let mixed = tempfile::tempdir().expect("mixed root");
    fs::write(mixed.path().join("unrelated"), b"other").unwrap();
    assert!(matches!(
        AccountStore::open_direct(mixed.path()).await,
        Err(StorageError::Unavailable)
    ));
    assert!(!mixed.path().join("accounts.db").exists());

    let root = tempfile::tempdir().expect("private root");
    let native = AccountStore::open_direct(root.path())
        .await
        .expect("direct");
    assert!(root.path().join("telegram-direct.v1").is_file());
    assert!(matches!(
        AccountStore::open(root.path()).await,
        Err(StorageError::RootLocked)
    ));
    let db = native.db.lock().await;
    let mut rows = db.query("PRAGMA user_version", ()).await.unwrap();
    assert_eq!(
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
        6
    );
    drop(rows);
    db.execute_batch("PRAGMA user_version = 4;").await.unwrap();
    drop(db);
    drop(native);
    assert!(matches!(
        AccountStore::open_direct(root.path()).await,
        Err(StorageError::Unavailable)
    ));
    assert!(matches!(
        AccountStore::open_config(root.path(), false).await,
        Err(StorageError::Unavailable)
    ));
}

#[tokio::test]
async fn upgrade_native_v5_keeps_active_owner_and_writer_evidence() {
    let root = tempfile::tempdir().expect("private root");
    let old = AccountStore::open(root.path()).await.expect("v4 schema");
    let db = old.db.lock().await;
    crate::service::telegram_auth::store::initialize(&db)
        .await
        .expect("v5 direct schema");
    let generation = "aa".repeat(16);
    db.execute(
        "INSERT INTO generations(id, issuer, subject, state, telegram_id)
         VALUES (?1, ?2, '101', 'active', 101)",
        params![generation.as_str(), DIRECT_ISSUER],
    )
    .await
    .expect("active native owner");
    db.execute(
        "INSERT INTO group_send_meta VALUES (1,zeroblob(32),100)",
        (),
    )
    .await
    .expect("existing writer metadata");
    db.execute(
        "INSERT INTO group_send_operations(issuer, subject, client, operation_id, generation,
         group_ref, fingerprint, reserved_at, state)
         VALUES (?1,'101','client','old',?2,'supergroup:42',zeroblob(32),100,'dispatching')",
        params![DIRECT_ISSUER, generation.as_str()],
    )
    .await
    .expect("existing writer operation");
    drop(db);
    drop(old);
    fs::write(root.path().join(DIRECT_MARKER), []).expect("v5 marker");

    let native = AccountStore::open_direct(root.path())
        .await
        .expect("upgrade");
    assert!(root.path().join("telegram-joins.v1").is_file());
    let active = native
        .active(DIRECT_ISSUER, "101")
        .await
        .expect("lookup")
        .expect("owner");
    assert_eq!(active.id(), generation);
    let db = native.db.lock().await;
    let mut rows = db
        .query(
            "SELECT user_version FROM pragma_user_version
         WHERE EXISTS (SELECT 1 FROM group_send_operations
                       WHERE operation_id='old' AND state='dispatching')",
            (),
        )
        .await
        .expect("check writer operation");
    assert_eq!(
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
        6
    );
}

#[tokio::test]
async fn damaged_ledger_blocks_restart_before_session_cleanup() {
    for damage in [
        "DROP TABLE join_operations",
        "DELETE FROM join_meta",
        "DROP TABLE group_send_operations",
        "DROP TABLE group_send_operations; CREATE TABLE group_send_operations(incompatible TEXT)",
        "PRAGMA user_version=5",
        "PRAGMA user_version=7",
    ] {
        let root = tempfile::tempdir().expect("private root");
        let store = AccountStore::open_direct(root.path())
            .await
            .expect("native");
        let starting = store.start_direct().await.expect("new session");
        fs::write(starting.session_file(), b"private").expect("pending session");
        store
            .db
            .lock()
            .await
            .execute_batch(damage)
            .await
            .expect("damage fixture");
        drop(store);
        assert!(
            matches!(
                AccountStore::open_direct(root.path()).await,
                Err(StorageError::Unavailable)
            ),
            "accepted {damage}"
        );
        assert!(starting.session_file().exists());
    }
}

#[tokio::test]
async fn incompatible_partial_v5_upgrade_rolls_back_all_join_objects() {
    let root = tempfile::tempdir().expect("private root");
    let old = AccountStore::open(root.path()).await.expect("v4 schema");
    let db = old.db.lock().await;
    crate::service::telegram_auth::store::initialize(&db)
        .await
        .expect("direct schema");
    db.execute_batch(
        "CREATE TABLE join_cooldowns(incompatible TEXT);
         INSERT INTO join_cooldowns VALUES('untouched');",
    )
    .await
    .expect("partial restore");
    drop(db);
    drop(old);
    fs::write(root.path().join(DIRECT_MARKER), []).expect("direct marker");
    assert!(matches!(
        AccountStore::open_direct(root.path()).await,
        Err(StorageError::Unavailable)
    ));
    let db = Builder::new_local(root.path().join("accounts.db"))
        .build()
        .await
        .expect("open")
        .connect()
        .expect("connect");
    assert!(!root.path().join("telegram-joins.v1").exists());
    let mut rows = db
        .query(
            "SELECT user_version FROM pragma_user_version
             WHERE NOT EXISTS (
                 SELECT 1 FROM sqlite_schema WHERE name IN ('join_meta','join_operations')
             ) AND EXISTS (SELECT 1 FROM join_cooldowns WHERE incompatible='untouched')",
            (),
        )
        .await
        .expect("migration rollback");
    assert_eq!(
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
        5
    );
}

#[tokio::test]
async fn direct_marker_rejects_old_v5_database_only_restore() {
    let old = tempfile::tempdir().expect("old private root");
    let store = AccountStore::open(old.path()).await.expect("v4 schema");
    let db = store.db.lock().await;
    crate::service::telegram_auth::store::initialize(&db)
        .await
        .expect("v5 schema");
    drop(db);
    drop(store);
    let legacy = fs::read(old.path().join("accounts.db")).expect("old direct database");
    let root = tempfile::tempdir().expect("private root");
    let fresh = AccountStore::open_direct(root.path()).await.expect("v6");
    drop(fresh);
    let path = root.path().join("accounts.db");
    fs::write(&path, &legacy).expect("restore old v5 data only");
    assert!(matches!(
        AccountStore::open_direct(root.path()).await,
        Err(StorageError::Unavailable)
    ));
    assert_eq!(fs::read(&path).expect("unchanged"), legacy);
}

#[tokio::test]
async fn missing_or_malformed_join_marker_blocks_session_cleanup() {
    for missing in [true, false] {
        let root = tempfile::tempdir().expect("private root");
        let store = AccountStore::open_direct(root.path()).await.expect("v6");
        let login = store.start_direct().await.expect("pending login");
        fs::write(login.session_file(), b"private").expect("session");
        drop(store);
        let marker = root.path().join("telegram-joins.v1");
        if missing {
            fs::rename(marker, root.path().join("misplaced")).expect("move marker");
        } else {
            fs::write(marker, b"invalid").expect("damage marker");
        }
        assert!(matches!(
            AccountStore::open_direct(root.path()).await,
            Err(StorageError::Unavailable)
        ));
        assert!(login.session_file().exists());
    }
}

#[tokio::test]
async fn native_root_refuses_legacy_start() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("direct");
    assert!(matches!(
        store.start("issuer", "101").await,
        Err(StorageError::Conflict)
    ));
}

#[tokio::test]
async fn pending_login_has_no_owner_rights() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("native");
    let pending = store.start_direct().await.expect("anonymous");
    assert!(store.active(DIRECT_ISSUER, "101").await.unwrap().is_none());
    assert!(matches!(
        store.activate_direct(&pending, 101, None).await,
        Err(StorageError::Conflict)
    ));
    store
        .begin_verification(&pending, 1)
        .await
        .expect("verification");
    assert!(matches!(
        store.activate(&pending, 101).await,
        Err(StorageError::Conflict)
    ));
    assert!(matches!(
        store.await_password(&pending).await,
        Err(StorageError::Conflict)
    ));
    assert!(matches!(
        store.load_group_send_grant(&pending, "writer").await,
        Err(StorageError::Missing)
    ));
    assert!(matches!(
        store.activate_direct(&pending, 101, Some(102)).await,
        Err(StorageError::Conflict)
    ));
    assert!(matches!(
        store.activate_direct(&pending, 101, None).await,
        Err(StorageError::Conflict)
    ));
    assert_eq!(
        store.status(DIRECT_ISSUER, "101").await.unwrap(),
        LinkState::Unlinked
    );
    assert_eq!(
        store.status(DIRECT_ISSUER, "102").await.unwrap(),
        LinkState::Unlinked
    );
    let retired = store.pending_retirements().await.unwrap();
    assert_eq!(retired.len(), 1);
    assert!(retired[0].generation() == &pending);
}

#[tokio::test]
async fn concurrent_logins_cannot_replace_active_owner() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("native");
    let a = store.start_direct().await.expect("attempt a");
    let b = store.start_direct().await.expect("attempt b");
    for attempt in [&a, &b] {
        store.begin_verification(attempt, 100).await.unwrap();
        fs::write(attempt.session_file(), b"authorized").unwrap();
    }
    let (first, second) = tokio::join!(
        store.activate_direct(&a, 101, Some(101)),
        store.activate_direct(&b, 101, None),
    );
    let winner = first.expect("first proof");
    assert!(winner == second.expect("second proof"));
    let duplicate = if winner == a { b } else { a };
    let retired = store.pending_retirements().await.expect("logout queue");
    assert_eq!(retired.len(), 1);
    assert!(retired[0].generation() == &duplicate);
    assert!(duplicate.session_file().exists());
    assert!(store.active(DIRECT_ISSUER, "101").await.unwrap() == Some(winner.clone()));
    assert_eq!(
        store.status(DIRECT_ISSUER, "101").await.unwrap(),
        LinkState::LinkedWithRevocationPending
    );
    let (grant, id) = store
        .load_group_send_grant(&winner, "writer")
        .await
        .unwrap();
    assert_eq!(id, Some(101));
    assert_eq!(grant.revision, 0);
    assert!(grant.group_refs.is_empty());
    assert!(matches!(
        store.activate_direct(&duplicate, 101, None).await,
        Err(StorageError::Conflict)
    ));
    drop(store);

    let store = AccountStore::open_direct(root.path())
        .await
        .expect("restart");
    assert!(store.active(DIRECT_ISSUER, "101").await.unwrap() == Some(winner.clone()));
    store
        .replace_group_send_grant(
            &winner,
            "writer",
            ReplaceGroupSendGrant {
                generation: winner.id().to_owned(),
                expected_revision: 0,
                group_refs: vec!["supergroup:42".to_owned()],
            },
        )
        .await
        .expect("consent");
    store
        .retire(DIRECT_ISSUER, "101", 110)
        .await
        .expect("explicit unlink");
    let db = store.db.lock().await;
    let mut rows = db
        .query("SELECT 1 FROM group_send_grants", ())
        .await
        .unwrap();
    assert!(rows.next().await.unwrap().is_none());
    drop(rows);
    drop(db);

    let next = store.start_direct().await.expect("reconnect");
    store.begin_verification(&next, 111).await.unwrap();
    let replacement = store
        .activate_direct(&next, 101, None)
        .await
        .expect("new proof");
    assert!(replacement != winner);
    let (grant, _) = store
        .load_group_send_grant(&replacement, "writer")
        .await
        .unwrap();
    assert!(grant.group_refs.is_empty());
}

#[tokio::test]
async fn native_restart_retires_uncertain_sessions_without_resuming_a_login() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("native");
    let starting = store.start_direct().await.unwrap();
    let verified = store.start_direct().await.unwrap();
    let cancelled = store.start_direct().await.unwrap();
    for attempt in [&starting, &verified, &cancelled] {
        fs::write(attempt.session_file(), b"private").unwrap();
    }
    store.begin_verification(&verified, 123).await.unwrap();
    store.begin_verification(&cancelled, 123).await.unwrap();
    store.retire_starting(&cancelled, 124).await.unwrap();
    drop(store);
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("restart");
    assert!(!starting.session_file().exists());
    let pending = store.pending_retirements().await.unwrap();
    assert_eq!(pending.len(), 2);
    for item in pending {
        assert!(item.session_file().exists());
        assert!(!item.expired_at(86_522));
        assert!(item.expired_at(86_523));
        assert!(matches!(
            store.activate_direct(item.generation(), 101, None).await,
            Err(StorageError::Conflict)
        ));
        store
            .finish_retirement(&item, RetirementOutcome::ManualRevocation)
            .await
            .unwrap();
        assert!(!item.session_file().exists());
        let db = store.db.lock().await;
        let mut rows = db
            .query(
                "SELECT 1 FROM generations WHERE id=?1",
                [item.generation().id()],
            )
            .await
            .expect("check purge");
        assert!(
            rows.next().await.unwrap().is_none(),
            "unowned manual row must be purged"
        );
    }
}

#[tokio::test]
async fn mixed_generation_namespaces_are_refused_before_restart_cleanup() {
    let root = tempfile::tempdir().expect("private root");
    let store = AccountStore::open_direct(root.path())
        .await
        .expect("native");
    let interrupted = store.start_direct().await.expect("starting challenge");
    fs::write(interrupted.session_file(), b"private").unwrap();
    store
        .db
        .lock()
        .await
        .execute(
            "UPDATE generations SET issuer='legacy', subject='101' WHERE id=?1",
            [interrupted.id()],
        )
        .await
        .expect("mixed fixture");
    drop(store);
    assert!(matches!(
        AccountStore::open_direct(root.path()).await,
        Err(StorageError::Unavailable)
    ));
    assert!(interrupted.session_file().exists());
}
