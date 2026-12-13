use super::*;
use crate::contracts::groups::AuthorKind;
use std::collections::HashMap;

fn attributed_edit(id: i32, kind: &str, user_id: &str) -> PendingChange {
    saved_edit(
        id,
        "edited",
        Some(serde_json::json!({
            "kind": kind, "user_id": user_id, "display_name": "Alice"
        })),
    )
}

#[tokio::test]
async fn avatar_authors_use_only_requested_live_messages_in_one_typed_group_and_generation() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    for (generation, group, user) in [
        (GENERATION, SUPERGROUP, "8"),
        ("other generation", BASIC, "9"),
    ] {
        journal
            .start_periods(generation, &[(group.into(), 1)], PeriodOrigin::Selection)
            .await
            .expect("select distinct stream");
        journal
            .append(generation, group, vec![attributed_edit(1, "user", user)])
            .await
            .expect("same message ID and name, different sender");
    }
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Selection)
        .await
        .expect("select basic group");
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                added(1, "original"),
                saved_edit(1, "legacy edit", None),
                attributed_edit(2, "bot", "10000000001"),
                added(3, "deleted"),
                PendingChange {
                    source: None,
                    change: Change::Deleted {
                        message_id: "3".into(),
                        deleted_at: String::new(),
                    },
                },
                added(4, "unrequested"),
                saved_edit(5, "legacy edit only", None),
            ],
        )
        .await
        .expect("store mixed observations");
    let before = page(&journal, BASIC, None, 10).await;
    let authors = journal
        .avatar_authors(GENERATION, BASIC, 1, &[1, 2, 3, 5, 6])
        .await
        .expect("look up retained senders");
    assert!(
        authors
            == HashMap::from([
                (1, (7, AuthorKind::User)),
                (2, (10_000_000_001, AuthorKind::Bot))
            ])
    );
    assert!(page(&journal, BASIC, None, 10).await == before);
    let other = journal
        .avatar_authors(GENERATION, SUPERGROUP, 1, &[1])
        .await
        .expect("look up supergroup sender");
    assert!(other == HashMap::from([(1, (8, AuthorKind::User))]));
}

#[tokio::test]
async fn avatar_authors_reject_contradictory_unknown_and_malformed_identities_per_message() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Selection)
        .await
        .expect("select group");
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                added(1, "same sender"),
                attributed_edit(1, "user", "7"),
                added(2, "different sender"),
                attributed_edit(2, "user", "8"),
                added(3, "different kind"),
                attributed_edit(3, "bot", "7"),
                added(4, "explicit unknown must not use original"),
                attributed_edit(4, "unknown", "7"),
                attributed_edit(5, "chat", "7"),
                attributed_edit(6, "user", "07"),
                attributed_edit(7, "user", "0"),
                attributed_edit(8, "user", "-7"),
                attributed_edit(9, "user", "7\0"),
                attributed_edit(10, "user", "9223372036854775807"),
            ],
        )
        .await
        .expect("store conflicting and invalid observations");
    let authors = journal
        .avatar_authors(GENERATION, BASIC, 1, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
        .await
        .expect("look up mixed batch");
    assert!(authors == HashMap::from([(1, (7, AuthorKind::User))]));
}

#[tokio::test]
async fn avatar_authors_reject_noncanonical_message_ids_even_if_the_index_cast_matches() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Selection)
        .await
        .expect("select group");
    let mut invalid_addition = added(1, "malformed original");
    if let Change::Added { message_id, .. } = &mut invalid_addition.change {
        *message_id = "01".into();
    }
    let mut invalid_edit = attributed_edit(2, "user", "8");
    if let Change::Edited { message_id, .. } = &mut invalid_edit.change {
        *message_id = "2\0suffix".into();
    }
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                invalid_addition,
                saved_edit(1, "legacy edit", None),
                invalid_edit,
                added(3, "valid"),
            ],
        )
        .await
        .expect("store mixed message IDs");
    let authors = journal
        .avatar_authors(GENERATION, BASIC, 1, &[1, 2, 3])
        .await
        .expect("look up canonical message IDs");
    assert!(authors == HashMap::from([(3, (7, AuthorKind::User))]));
}

#[tokio::test]
async fn avatar_authors_apply_logical_retention_to_both_positions_without_pruning() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Selection)
        .await
        .expect("select group");
    journal
        .append_at(
            GENERATION,
            BASIC,
            vec![added(1, "expired"), added(2, "expired original")],
            at(UtcTimestamp::now().unix_seconds() - 200),
        )
        .await
        .expect("store expired messages");
    journal
        .append(
            GENERATION,
            BASIC,
            vec![saved_edit(2, "legacy edit", None), added(3, "current")],
        )
        .await
        .expect("store retained messages");
    drop(journal);
    let journal = open(
        root.path(),
        Retention {
            seconds: 100,
            ..DEFAULT_RETENTION
        },
    )
    .await;
    let authors = journal
        .avatar_authors(GENERATION, BASIC, 1, &[1, 2, 3])
        .await
        .expect("look up before physical cleanup");
    assert!(authors == HashMap::from([(3, (7, AuthorKind::User))]));
    let db = journal.db.lock().await;
    assert_eq!(
        load_stream(&db, GENERATION, BASIC)
            .await
            .expect("stream")
            .base_seq,
        0
    );
}

#[tokio::test]
async fn avatar_authors_require_the_exact_proven_period_even_for_legacy_edit_fallback() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Unproven)
        .await
        .expect("restore unknown start");
    journal
        .append(
            GENERATION,
            BASIC,
            vec![added(1, "old"), added(2, "last old")],
        )
        .await
        .expect("store previous period");
    assert!(
        journal
            .avatar_authors(GENERATION, BASIC, 1, &[1, 2])
            .await
            .expect("unproven start")
            .is_empty()
    );
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 3)], PeriodOrigin::Selection)
        .await
        .expect("reselect group");
    journal
        .append(
            GENERATION,
            BASIC,
            vec![saved_edit(2, "legacy edit", None), added(3, "new")],
        )
        .await
        .expect("store current period");
    assert!(
        journal
            .avatar_authors(GENERATION, BASIC, 1, &[3])
            .await
            .expect("stale epoch")
            .is_empty()
    );
    let authors = journal
        .avatar_authors(GENERATION, BASIC, 3, &[1, 2, 3])
        .await
        .expect("look up current period");
    assert!(authors == HashMap::from([(3, (7, AuthorKind::User))]));
}
