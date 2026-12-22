use super::*;

#[path = "avatar_tests.rs"]
mod avatar_tests;

const OWNER: &str = "fixture owner";
const BASIC: &str = "chat:42";
const SUPERGROUP: &str = "supergroup:42";
const GENERATION: &str = "first generation";
const DEFAULT_RETENTION: Retention = Retention {
    seconds: 86_400,
    bytes: 64 * 1024 * 1024,
};

fn edit(source: &str, body: &str) -> PendingChange {
    PendingChange {
        source: Some(source.into()),
        change: Change::Edited {
            message_id: "104".into(),
            edited_at: "2026-11-21T10:04:01Z".into(),
            author: None,
            text: body.into(),
        },
    }
}

fn at(seconds: i64) -> UtcTimestamp {
    UtcTimestamp::from_unix_seconds(seconds).expect("test observation time")
}

async fn open(root: &Path, limits: Retention) -> GroupJournal {
    GroupJournal::open(root, limits)
        .await
        .expect("open private journal")
}

async fn page(journal: &GroupJournal, group: &str, after: Option<&str>, limit: usize) -> Page {
    let PageResult::Page(page) = journal
        .page(GENERATION, OWNER, group, after, limit)
        .await
        .expect("read journal page")
    else {
        panic!("expected a journal page");
    };
    page
}

#[tokio::test]
async fn restart_replays_same_second_edits_and_keeps_group_types_separate() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    for group in [BASIC, SUPERGROUP] {
        assert!(
            journal
                .enable(GENERATION, group, 1)
                .await
                .expect("enable group")
        );
    }
    let initial = page(&journal, BASIC, None, 100).await;
    assert_eq!(initial.base_seq, "0");
    assert!(initial.entries.is_empty());
    assert!(!initial.has_more);
    for group in [BASIC, SUPERGROUP] {
        journal
            .append(
                GENERATION,
                group,
                vec![edit("42", "first edit"), edit("43", "second edit")],
            )
            .await
            .expect("commit both edits");
    }
    let first_page = page(&journal, BASIC, Some(&initial.base_cursor), 1).await;
    assert!(first_page.has_more);
    assert_eq!(first_page.entries[0].seq, "1");
    let last_page = page(&journal, BASIC, Some(&first_page.entries[0].cursor), 1).await;
    assert_eq!(last_page.base_seq, "1");
    assert_eq!(last_page.entries[0].seq, "2");
    assert!(!last_page.has_more);
    drop(journal);

    let journal = open(root.path(), DEFAULT_RETENTION).await;
    assert!(
        !journal
            .enable(GENERATION, BASIC, 1)
            .await
            .expect("existing group")
    );
    journal
        .append(GENERATION, BASIC, vec![edit("42", "duplicate delivery")])
        .await
        .expect("duplicate is safe");
    let replay = page(&journal, BASIC, Some(&initial.base_cursor), 1).await;
    assert_eq!(
        serde_json::to_value(&first_page).expect("original response"),
        serde_json::to_value(&replay).expect("retry response")
    );
    let empty = page(&journal, BASIC, Some(&last_page.entries[0].cursor), 100).await;
    assert_eq!(empty.base_seq, "2");
    assert_eq!(empty.base_cursor, last_page.entries[0].cursor);
    assert!(empty.entries.is_empty());
    assert!(!empty.has_more);
    assert_ne!(
        page(&journal, SUPERGROUP, None, 100).await.stream_id,
        initial.stream_id
    );
    assert!(matches!(
        journal
            .page(GENERATION, OWNER, SUPERGROUP, Some(&initial.base_cursor), 1)
            .await
            .expect("typed cursor validation"),
        PageResult::InvalidCursor
    ));
}

#[tokio::test]
async fn expiration_and_rebinding_return_the_earliest_boundary_to_the_same_owner() {
    let root = tempfile::tempdir().expect("journal directory");
    let limits = Retention {
        seconds: 100,
        ..DEFAULT_RETENTION
    };
    let journal = open(root.path(), limits).await;
    assert!(GroupJournal::exists(root.path()));
    journal
        .enable(GENERATION, BASIC, 1)
        .await
        .expect("enable group");
    let initial = page(&journal, BASIC, None, 100).await;
    let now = UtcTimestamp::now().unix_seconds();
    journal
        .append_at(GENERATION, BASIC, vec![edit("7", "old")], at(now - 101))
        .await
        .expect("seed expired edit");
    journal
        .append(GENERATION, BASIC, vec![edit("8", "current")])
        .await
        .expect("seed current edit");
    journal.reap().await.expect("run retention maintenance");
    drop(journal);

    let journal = open(root.path(), limits).await;
    let PageResult::Expired(expired) = journal
        .page(GENERATION, OWNER, BASIC, Some(&initial.base_cursor), 100)
        .await
        .expect("expired cursor response")
    else {
        panic!("expected expired cursor");
    };
    assert_eq!(expired.stream_id, initial.stream_id);
    assert_eq!(expired.base_seq, "1");
    assert_eq!(
        page(&journal, BASIC, Some(&expired.base_cursor), 100)
            .await
            .entries[0]
            .seq,
        "2"
    );

    journal
        .retire(GENERATION)
        .await
        .expect("retire old account link");
    assert!(matches!(
        journal.enable(GENERATION, BASIC, 1).await,
        Err(StorageError::Missing)
    ));
    journal.enable("new", BASIC, 1).await.expect("relink group");
    assert_eq!(
        journal
            .generations_after("")
            .await
            .expect("active journal generations"),
        ["new"]
    );
    assert!(
        journal
            .generations_after("new")
            .await
            .expect("end of generation scan")
            .is_empty()
    );
    let PageResult::Expired(relinked) = journal
        .page("new", OWNER, BASIC, Some(&initial.base_cursor), 100)
        .await
        .expect("old generation response")
    else {
        panic!("expected expired cursor from old generation");
    };
    assert_ne!(relinked.stream_id, initial.stream_id);
    assert_eq!(relinked.base_seq, "0");
    assert!(matches!(
        journal
            .page("new", "other owner", BASIC, Some(&initial.base_cursor), 100)
            .await
            .expect("owner-bound cursor validation"),
        PageResult::InvalidCursor
    ));

    drop(journal);
    std::fs::remove_file(root.path().join(JOURNAL_DB)).expect("recreate lost journal");
    let journal = open(root.path(), limits).await;
    journal
        .enable("new", BASIC, 1)
        .await
        .expect("recreate group");
    let PageResult::Expired(recreated) = journal
        .page("new", OWNER, BASIC, Some(&relinked.base_cursor), 100)
        .await
        .expect("recreated journal response")
    else {
        panic!("expected expired cursor from lost journal");
    };
    assert_ne!(recreated.stream_id, relinked.stream_id);
    assert_eq!(recreated.base_seq, "0");
}

#[tokio::test]
async fn byte_retention_keeps_whole_entries_and_independent_deletion_attribution() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(
        root.path(),
        Retention {
            bytes: 20_000,
            ..DEFAULT_RETENTION
        },
    )
    .await;
    journal
        .enable(GENERATION, BASIC, 1)
        .await
        .expect("enable group");
    let body = "\u{0001}".repeat(2_000);
    journal
        .append(
            GENERATION,
            BASIC,
            vec![edit("10", &body), edit("11", &body), edit("12", &body)],
        )
        .await
        .expect("commit page entries");
    let retained = page(&journal, BASIC, None, 100).await;
    assert_eq!(retained.base_seq, "2");
    assert_eq!(retained.entries.len(), 1);
    assert_eq!(retained.entries[0].seq, "3");
    assert!(
        journal
            .known_source(GENERATION, BASIC, "10")
            .await
            .expect("lookup deduplication key")
    );
    assert!(
        journal
            .known_message(GENERATION, BASIC, "104")
            .await
            .expect("lookup text index")
    );
    journal
        .append(
            GENERATION,
            BASIC,
            vec![PendingChange {
                source: Some("13".into()),
                change: Change::Deleted {
                    message_id: "104".into(),
                    deleted_at: String::new(),
                },
            }],
        )
        .await
        .expect("commit deletion");
    assert!(
        !journal
            .known_message(GENERATION, BASIC, "104")
            .await
            .expect("lookup deletion")
    );
    let deletion = page(&journal, BASIC, Some(&retained.entries[0].cursor), 100).await;
    assert!(matches!(
        &deletion.entries[0].change,
        Change::Deleted { deleted_at, .. } if deleted_at == &deletion.entries[0].observed_at
    ));
}

#[tokio::test]
async fn page_stops_at_the_encoded_byte_cap_between_escaped_entries() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .enable(GENERATION, BASIC, 1)
        .await
        .expect("enable group");
    let body = "\u{0001}".repeat(4_096);
    journal
        .append(
            GENERATION,
            BASIC,
            (0..20)
                .map(|source| edit(&source.to_string(), &body))
                .collect(),
        )
        .await
        .expect("commit page entries");
    let first = page(&journal, BASIC, None, 100).await;
    assert!(first.has_more);
    assert!(serde_json::to_vec(&first).expect("page encoding").len() <= MAX_PAGE_BYTES);
    let last_entry = first.entries.last().expect("whole entries");
    let rest = page(&journal, BASIC, Some(&last_entry.cursor), 100).await;
    assert_eq!(first.entries.len() + rest.entries.len(), 20);
    assert_eq!(rest.entries[0].seq, (first.entries.len() + 1).to_string());
    assert!(!rest.has_more);
}

#[tokio::test]
async fn failed_batch_advances_neither_boundary_nor_deduplication_index() {
    let root = tempfile::tempdir().expect("journal directory");
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .enable(GENERATION, BASIC, 1)
        .await
        .expect("enable group");
    let initial = page(&journal, BASIC, None, 100).await;
    journal
        .db
        .lock()
        .await
        .execute_batch(
            "CREATE TRIGGER interrupt_second_insert BEFORE INSERT ON group_entries
             WHEN new.seq = 2 BEGIN SELECT RAISE(ABORT, 'test interruption'); END;",
        )
        .await
        .expect("simulate an interrupted journal write");

    let changes = || vec![edit("42", "first edit"), edit("43", "second edit")];
    assert!(matches!(
        journal.append(GENERATION, BASIC, changes()).await,
        Err(StorageError::Unavailable)
    ));
    let interrupted = page(&journal, BASIC, Some(&initial.base_cursor), 100).await;
    assert_eq!(interrupted.base_seq, "0");
    assert!(interrupted.entries.is_empty());
    assert!(
        !journal
            .known_source(GENERATION, BASIC, "42")
            .await
            .expect("lookup source")
    );
    assert!(
        !journal
            .known_message(GENERATION, BASIC, "104")
            .await
            .expect("lookup text ID")
    );

    journal
        .db
        .lock()
        .await
        .execute_batch("DROP TRIGGER interrupt_second_insert;")
        .await
        .expect("restore writable journal");
    journal
        .append(GENERATION, BASIC, changes())
        .await
        .expect("retry interrupted batch");
    let retried = page(&journal, BASIC, Some(&initial.base_cursor), 100).await;
    assert_eq!(
        retried
            .entries
            .iter()
            .map(|entry| entry.seq.as_str())
            .collect::<Vec<_>>(),
        ["1", "2"]
    );
}

const READER_START: crate::service::storage::RecordingStart =
    crate::service::storage::RecordingStart {
        epoch: 1,
        pts: 42,
        started_at: Some(1_700_000_000),
    };

fn added(id: i32, text: &str) -> PendingChange {
    use crate::contracts::groups::{Author, AuthorKind, ReplyKind};
    PendingChange {
        source: None,
        change: Change::Added {
            message_id: id.to_string(),
            text: text.into(),
            posted_at: "2026-11-21T10:00:00Z".into(),
            author: Author {
                kind: AuthorKind::User,
                user_id: Some("7".into()),
                display_name: Some("Alice".into()),
                username: None,
            },
            reply_kind: ReplyKind::None,
            reply_to_message_id: None,
        },
    }
}

async fn reader_page(
    journal: &GroupJournal,
    cursor: Option<&str>,
    limit: usize,
) -> serde_json::Value {
    let MessagePageResult::Page(page) = journal
        .messages(GENERATION, OWNER, BASIC, READER_START, cursor, limit)
        .await
        .unwrap()
    else {
        panic!("expected reader page")
    };
    serde_json::to_value(page).unwrap()
}

fn saved_edit(id: i32, text: &str, author: Option<serde_json::Value>) -> PendingChange {
    let mut value = serde_json::json!({
        "type": "edited",
        "message_id": id.to_string(),
        "edited_at": "2026-11-21T10:04:01Z",
        "text": text
    });
    if let Some(author) = author {
        value["author"] = author;
    }
    PendingChange {
        source: None,
        change: serde_json::from_value(value).expect("saved edit"),
    }
}

#[tokio::test]
async fn reader_uses_captured_edit_author_and_retained_addition_for_legacy_edits() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    let unknown = serde_json::json!({
        "kind": "unknown", "user_id": null, "display_name": null, "username": null
    });
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                saved_edit(1, "legacy edit only", None),
                added(2, "old addition"),
                saved_edit(2, "legacy edit", None),
                added(3, "previously attributed"),
                saved_edit(3, "sender unavailable", Some(unknown.clone())),
            ],
        )
        .await
        .unwrap();
    drop(journal);
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    let replay = serde_json::to_value(page(&journal, BASIC, None, 100).await).unwrap();
    assert!(replay["entries"][0]["change"].get("author").is_none());
    assert!(replay["entries"][2]["change"].get("author").is_none());
    let retained = reader_page(&journal, None, 100).await;
    assert!(retained["messages"][2]["author"].is_null());
    assert_eq!(retained["messages"][1]["author"]["display_name"], "Alice");
    assert_eq!(retained["messages"][0]["author"], unknown);
    assert_eq!(replay["entries"][4]["change"]["author"], unknown);
}

#[tokio::test]
async fn escaped_edit_authors_count_toward_replay_and_reader_page_limits() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    let author = serde_json::json!({
        "kind": "bot", "user_id": "9007199254740993",
        "display_name": "\u{0001}".repeat(256), "username": null
    });
    // Two texts fit on one page until JSON escaping expands each author's name to 1536 bytes.
    let text = "x".repeat(MAX_PAGE_BYTES / 2 - 1024);
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                saved_edit(1, &text, Some(author.clone())),
                saved_edit(2, &text, Some(author.clone())),
            ],
        )
        .await
        .unwrap();
    let first = page(&journal, BASIC, None, 100).await;
    assert_eq!(first.entries.len(), 1);
    assert!(first.has_more);
    let second = page(&journal, BASIC, Some(&first.entries[0].cursor), 100).await;
    assert!(!second.has_more);
    for (page, id) in [(first, "1"), (second, "2")] {
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
        assert_eq!(page.entries.len(), 1);
        let change = serde_json::to_value(&page.entries[0].change).unwrap();
        assert_eq!(change["message_id"], id);
        assert_eq!(change["author"], author);
    }
    let first = reader_page(&journal, None, 100).await;
    let second = reader_page(&journal, Some(first["next_cursor"].as_str().unwrap()), 100).await;
    assert!(second["next_cursor"].is_null());
    for (page, id) in [(first, "2"), (second, "1")] {
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_PAGE_BYTES);
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        assert_eq!(page["messages"][0]["message_id"], id);
        assert_eq!(page["messages"][0]["author"], author);
    }
}

#[tokio::test]
async fn reader_projects_retained_messages_and_paginates_in_numeric_order() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    let empty = reader_page(&journal, None, 10).await;
    assert_eq!(empty["has_changes"], false);
    assert_eq!(empty["recording_started_at"], "2023-11-14T22:13:20Z");
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                added(99, "older"),
                added(103, "remove me"),
                added(104, "first"),
                edit("a", "replacement\0with embedded NUL"),
                PendingChange {
                    source: None,
                    change: Change::Deleted {
                        message_id: "103".into(),
                        deleted_at: String::new(),
                    },
                },
                PendingChange {
                    source: None,
                    change: Change::Gap {
                        reason: GapReason::UpstreamDisconnect,
                    },
                },
            ],
        )
        .await
        .unwrap();
    let first = reader_page(&journal, None, 1).await;
    assert_eq!(first["messages"][0]["message_id"], "104");
    assert_eq!(
        first["messages"][0]["text"],
        "replacement\0with embedded NUL"
    );
    assert_eq!(first["messages"][0]["posted_at"], "2026-11-21T10:00:00Z");
    assert_eq!(first["messages"][0]["author"]["display_name"], "Alice");
    assert_eq!(first["has_gap"], true);
    assert!(first["retained_from"].is_string());
    let cursor = first["next_cursor"].as_str().unwrap();
    assert!(valid_message_cursor(cursor));
    let replay_cursor = page(&journal, BASIC, None, 1).await.base_cursor;
    assert!(!valid_message_cursor(&replay_cursor));
    assert!(matches!(
        journal
            .messages(
                GENERATION,
                OWNER,
                BASIC,
                READER_START,
                Some(&format!("1~{replay_cursor}")),
                20
            )
            .await
            .unwrap(),
        MessagePageResult::InvalidCursor
    ));
    assert!(matches!(
        journal
            .messages(
                GENERATION,
                "different owner",
                BASIC,
                READER_START,
                Some(cursor),
                20
            )
            .await
            .unwrap(),
        MessagePageResult::InvalidCursor
    ));
    let resumed = crate::service::storage::RecordingStart {
        epoch: 3,
        ..READER_START
    };
    assert!(matches!(
        journal
            .messages(GENERATION, OWNER, BASIC, resumed, Some(cursor), 20)
            .await
            .unwrap(),
        MessagePageResult::Expired
    ));
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                added(105, "arrived during paging"),
                edit("b", "another edit"),
            ],
        )
        .await
        .unwrap();
    let second = reader_page(&journal, Some(cursor), 10).await;
    assert_eq!(second["messages"].as_array().unwrap().len(), 1);
    assert_eq!(second["messages"][0]["message_id"], "99");
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        reader_page(&journal, None, 10).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn reader_drops_pruned_bodies_and_expires_anchors_without_revealing_other_streams() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(
        root.path(),
        Retention {
            bytes: 5000,
            ..DEFAULT_RETENTION
        },
    )
    .await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    journal
        .append(
            GENERATION,
            BASIC,
            vec![added(99, "first"), added(104, "older body")],
        )
        .await
        .unwrap();
    let first = reader_page(&journal, None, 1).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    journal
        .append(
            GENERATION,
            BASIC,
            vec![
                added(105, &"x".repeat(4500)),
                edit("orphan", "only surviving edit"),
            ],
        )
        .await
        .unwrap();
    assert!(matches!(
        journal
            .messages(GENERATION, OWNER, BASIC, READER_START, Some(cursor), 10)
            .await
            .unwrap(),
        MessagePageResult::Expired
    ));
    let refreshed = reader_page(&journal, None, 10).await;
    let edited = refreshed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["message_id"] == "104")
        .unwrap();
    assert_eq!(edited["text"], "only surviving edit");
    assert!(edited["author"].is_null());
    assert!(edited["posted_at"].is_null());
    assert!(edited["edited_at"].is_string());
}

#[tokio::test]
async fn reader_migrates_v1_entries_and_bounds_escaped_text_pages() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    let text = "\u{0001}".repeat(4096);
    journal
        .append(
            GENERATION,
            BASIC,
            (1..=20).map(|id| added(id, &text)).collect(),
        )
        .await
        .unwrap();
    journal
        .append(
            GENERATION,
            BASIC,
            vec![PendingChange {
                source: None,
                change: Change::Deleted {
                    message_id: "20".into(),
                    deleted_at: String::new(),
                },
            }],
        )
        .await
        .unwrap();
    let original_replay = page(&journal, BASIC, None, 10).await;
    journal
        .db
        .lock()
        .await
        .execute_transactional_batch(
            "DROP TRIGGER group_reader_text;
             DROP TRIGGER group_reader_deleted;
             DROP INDEX group_reader_gaps;
             DROP TABLE group_reader_messages;
             DROP TABLE group_recording_periods;
             DROP TABLE group_period_restore;
             PRAGMA user_version=1;",
        )
        .await
        .unwrap();
    drop(journal);
    let migrated = open(root.path(), DEFAULT_RETENTION).await;
    let first = reader_page(&migrated, None, 100).await;
    assert!(serde_json::to_vec(&first).unwrap().len() <= MAX_PAGE_BYTES);
    assert_eq!(first["messages"][0]["message_id"], "19");
    let next = reader_page(&migrated, Some(first["next_cursor"].as_str().unwrap()), 100).await;
    assert_eq!(
        first["messages"].as_array().unwrap().len() + next["messages"].as_array().unwrap().len(),
        19
    );
    assert_eq!(
        serde_json::to_value(page(&migrated, BASIC, None, 10).await).unwrap(),
        serde_json::to_value(original_replay).unwrap()
    );
}

#[tokio::test]
async fn projection_version_tracks_off_page_changes_retention_recording_and_stream() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    async fn version(journal: &GroupJournal, epoch: u64, group: &str) -> String {
        let start = crate::service::storage::RecordingStart {
            epoch,
            ..READER_START
        };
        let MessagePageResult::Page(page) = journal
            .messages(GENERATION, OWNER, group, start, None, 1)
            .await
            .unwrap()
        else {
            panic!("versioned page")
        };
        serde_json::to_value(page).unwrap()["projection_version"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let pending = version(&journal, 1, BASIC).await;
    assert_eq!(version(&journal, 1, BASIC).await, pending);
    assert_ne!(version(&journal, 2, BASIC).await, pending);
    assert_ne!(version(&journal, 1, SUPERGROUP).await, pending);

    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    let before = version(&journal, 1, BASIC).await;
    assert_ne!(before, pending);
    journal
        .append(
            GENERATION,
            BASIC,
            vec![added(104, "old"), added(105, "visible")],
        )
        .await
        .unwrap();
    let first = version(&journal, 1, BASIC).await;
    journal
        .append(GENERATION, BASIC, vec![edit("200", "off-page edit")])
        .await
        .unwrap();
    let changed = version(&journal, 1, BASIC).await;
    assert_ne!(changed, first);
    assert_ne!(changed, version(&journal, 2, BASIC).await);
    assert_eq!(
        reader_page(&journal, None, 1).await["messages"][0]["text"],
        "visible"
    );
    drop(journal);
    let journal = open(
        root.path(),
        Retention {
            seconds: 0,
            ..DEFAULT_RETENTION
        },
    )
    .await;
    let pruned = version(&journal, 1, BASIC).await;
    assert_ne!(changed, pruned);
    assert_eq!(pruned, version(&journal, 1, BASIC).await);
    drop(journal);
    std::fs::remove_file(root.path().join(JOURNAL_DB)).unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    assert_ne!(before, version(&journal, 1, BASIC).await);
}

async fn replay(journal: &GroupJournal, group: &str, epoch: u64) -> serde_json::Value {
    serde_json::to_value(
        journal
            .replay_start(GENERATION, OWNER, group, epoch)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn period_replay_starts_before_first_event_and_moves_only_on_reselection() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(
            GENERATION,
            &[(BASIC.into(), 1), (SUPERGROUP.into(), 1)],
            PeriodOrigin::Selection,
        )
        .await
        .unwrap();
    let fresh = replay(&journal, BASIC, 1).await;
    assert_eq!(fresh["state"], "known");
    assert_eq!(fresh["base_seq"], "0");
    assert!(
        page(&journal, BASIC, fresh["base_cursor"].as_str(), 5)
            .await
            .entries
            .is_empty()
    );
    assert!(journal.enable(GENERATION, BASIC, 1).await.unwrap());
    assert!(!journal.enable(GENERATION, BASIC, 1).await.unwrap());
    journal
        .append(GENERATION, BASIC, vec![edit("a", "one"), edit("b", "two")])
        .await
        .unwrap();
    let first = page(&journal, BASIC, fresh["base_cursor"].as_str(), 5).await;
    assert_eq!(first.entries.len(), 2);
    let other = replay(&journal, SUPERGROUP, 1).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 3)], PeriodOrigin::Selection)
        .await
        .unwrap();
    drop(journal);
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    let restarted = replay(&journal, BASIC, 3).await;
    assert_eq!(restarted["base_seq"], "2");
    assert_eq!(restarted["base_cursor"], first.entries[1].cursor);
    assert_eq!(replay(&journal, SUPERGROUP, 1).await, other);
    assert!(!journal.enable(GENERATION, BASIC, 3).await.unwrap());
}

#[tokio::test]
async fn period_replay_reports_logical_retention_without_mutating_the_journal() {
    let root = tempfile::tempdir().unwrap();
    let limits = Retention {
        seconds: 100,
        ..DEFAULT_RETENTION
    };
    let journal = open(root.path(), limits).await;
    journal
        .start_periods(GENERATION, &[(BASIC.into(), 1)], PeriodOrigin::Selection)
        .await
        .unwrap();
    let now = UtcTimestamp::now().unix_seconds();
    journal
        .append_at(GENERATION, BASIC, vec![edit("old", "old")], at(now - 101))
        .await
        .unwrap();
    for _ in 0..2 {
        let start = replay(&journal, BASIC, 1).await;
        assert_eq!(start["state"], "truncated");
        assert_eq!(start["base_seq"], "1");
        let db = journal.db.lock().await;
        assert_eq!(
            load_stream(&db, GENERATION, BASIC).await.unwrap().base_seq,
            0
        );
    }
    journal
        .append(GENERATION, BASIC, vec![edit("new", "current")])
        .await
        .unwrap();
    let start = replay(&journal, BASIC, 1).await;
    let page = page(&journal, BASIC, start["base_cursor"].as_str(), 4).await;
    assert_eq!(page.entries[0].seq, "2");
}

#[tokio::test]
async fn legacy_periods_prove_empty_stream_starts_and_preserve_unknown_across_restart() {
    let root = tempfile::tempdir().unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.enable(GENERATION, BASIC, 1).await.unwrap();
    journal
        .append(GENERATION, BASIC, vec![edit("added:10", "ambiguous")])
        .await
        .unwrap();
    journal
        .start_periods(
            GENERATION,
            &[(BASIC.into(), 1), (SUPERGROUP.into(), 2)],
            PeriodOrigin::Upgrade,
        )
        .await
        .unwrap();
    assert_eq!(
        replay(&journal, BASIC, 1).await,
        serde_json::json!({"state":"unknown"})
    );
    assert!(journal.enable(GENERATION, SUPERGROUP, 2).await.unwrap());
    journal
        .append(GENERATION, SUPERGROUP, vec![edit("added:10", "new")])
        .await
        .unwrap();
    drop(journal);
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .start_periods(
            GENERATION,
            &[(BASIC.into(), 1), (SUPERGROUP.into(), 2)],
            PeriodOrigin::Upgrade,
        )
        .await
        .unwrap();
    assert_eq!(replay(&journal, SUPERGROUP, 2).await["base_seq"], "0");
    assert_eq!(
        replay(&journal, BASIC, 1).await,
        serde_json::json!({"state":"unknown"})
    );
}

#[tokio::test]
async fn restored_selection_with_a_missing_journal_cannot_prove_an_empty_period() {
    use crate::service::storage::{AccountStore, RecordingSettings};
    let root = tempfile::tempdir().unwrap();
    let store = AccountStore::open(root.path()).await.unwrap();
    let account = store.start("issuer", "owner").await.unwrap();
    store.activate(&account, 1).await.unwrap();
    store
        .save_recordings(
            &account,
            0,
            &RecordingSettings {
                revision: READER_START.epoch,
                groups: [(BASIC.into(), READER_START)].into(),
            },
        )
        .await
        .unwrap();
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.restore_periods(&store).await.unwrap();
    let boundary = journal
        .replay_start(account.id(), OWNER, BASIC, READER_START.epoch)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(boundary).unwrap(),
        serde_json::json!({"state":"unknown"})
    );
}

#[tokio::test]
async fn interrupted_legacy_upgrade_preserves_proof_for_remaining_empty_groups() {
    use crate::service::storage::{AccountStore, RecordingSettings};
    let root = tempfile::tempdir().unwrap();
    let store = AccountStore::open(root.path()).await.unwrap();
    let account = store.start("issuer", "owner").await.unwrap();
    store.activate(&account, 1).await.unwrap();
    store
        .save_recordings(
            &account,
            0,
            &RecordingSettings {
                revision: READER_START.epoch,
                groups: [
                    (BASIC.into(), READER_START),
                    (SUPERGROUP.into(), READER_START),
                ]
                .into(),
            },
        )
        .await
        .unwrap();
    let legacy = open(root.path(), DEFAULT_RETENTION).await;
    legacy.enable(account.id(), BASIC, 1).await.unwrap();
    legacy
        .db
        .lock()
        .await
        .execute_batch("DROP TABLE group_recording_periods; PRAGMA user_version = 2;")
        .await
        .unwrap();
    drop(legacy);
    // The process stopped after schema installation and before restoring accounts.
    drop(open(root.path(), DEFAULT_RETENTION).await);
    let journal = open(root.path(), DEFAULT_RETENTION).await;
    journal.restore_periods(&store).await.unwrap();
    for group in [BASIC, SUPERGROUP] {
        let boundary = journal
            .replay_start(account.id(), OWNER, group, READER_START.epoch)
            .await
            .unwrap();
        let json = serde_json::to_value(boundary).unwrap();
        assert_eq!(json["state"], "known");
        assert_eq!(json["base_seq"], "0");
    }
}

#[tokio::test]
async fn capture_timing_only_reports_additions_retained_at_commit() {
    let root = tempfile::tempdir().expect("journal directory");
    let mut journal = open(
        root.path(),
        Retention {
            bytes: 256 * 1024,
            ..DEFAULT_RETENTION
        },
    )
    .await;
    journal.enable(GENERATION, BASIC, 1).await.expect("enable");
    let (tx, rx) = std::sync::mpsc::sync_channel(64);
    journal.timing = Some(timing::Reporter::new(tx));
    let body = "x".repeat(4096);
    journal
        .append_batch(
            GENERATION,
            BASIC,
            (1..=64).map(|id| added(id, &body)).collect(),
            UtcTimestamp::now(),
            Some(timing::Batch::new(false, None, None)),
        )
        .await
        .expect("commit with byte retention");

    let retained = page(&journal, BASIC, None, 100).await;
    let base: i64 = retained.base_seq.parse().expect("base sequence");
    assert!(
        (1..64).contains(&base),
        "fixture must prune part of this batch"
    );
    let reported: Vec<_> = rx
        .try_iter()
        .map(|sample| {
            let json = sample.timing_json();
            assert_eq!(json["dropped_before"], 0);
            json["seq"].as_i64().expect("sequence")
        })
        .collect();
    assert_eq!(reported, (base + 1..=64).collect::<Vec<_>>());
}

#[test]
fn concurrent_capture_timing_reports_all_drops_on_the_next_success() {
    use std::sync::{Barrier, mpsc};
    use std::time::Instant;

    // Each round starts with one free slot and ends with exactly one queued sample.
    const WRITERS: usize = 8;
    const ROUNDS: usize = 256;
    let (tx, rx) = mpsc::sync_channel(1);
    let reporter = timing::Reporter::new(tx);
    let turn = Barrier::new(WRITERS + 1);
    let mut samples = Vec::new();
    std::thread::scope(|scope| {
        for _ in 0..WRITERS {
            scope.spawn(|| {
                let change = added(1, "text").change;
                for seq in 1..=ROUNDS {
                    let mut batch = timing::Batch::new(false, None, None);
                    batch.inserting(seq as i64, &change);
                    turn.wait();
                    batch.committed(&reporter, "stream", UtcTimestamp::now(), Instant::now());
                    turn.wait();
                }
            });
        }
        for _ in 0..ROUNDS {
            turn.wait();
            turn.wait();
            samples.push(rx.try_recv());
        }
    });
    for (round, sample) in samples.into_iter().enumerate() {
        let json = sample.expect("one success").timing_json();
        assert_eq!(
            json["dropped_before"],
            if round == 0 { 0 } else { WRITERS - 1 }
        );
    }
}

#[tokio::test]
async fn capture_timing_applies_the_sample_limit_to_the_retained_additions() {
    // Exercise retention cutting both inside and past the unsampled prefix.
    for size in [4096, 230] {
        let root = tempfile::tempdir().expect("journal directory");
        let mut journal = open(
            root.path(),
            Retention {
                bytes: 256 * 1024,
                ..DEFAULT_RETENTION
            },
        )
        .await;
        journal.enable(GENERATION, BASIC, 1).await.expect("enable");
        let (tx, rx) = std::sync::mpsc::sync_channel(256);
        journal.timing = Some(timing::Reporter::new(tx));
        let body = "x".repeat(size);
        let changes = (1..=540)
            .map(|id| {
                if id % 4 == 0 {
                    edit(&format!("edit:{id}"), &body)
                } else {
                    added(id, &body)
                }
            })
            .collect();
        journal
            .append_batch(
                GENERATION,
                BASIC,
                changes,
                UtcTimestamp::now(),
                Some(timing::Batch::new(false, None, None)),
            )
            .await
            .expect("commit oversized batch");
        let page = page(&journal, BASIC, None, 1).await;
        let base: i64 = page.base_seq.parse().expect("base sequence");
        assert!(base > 0);
        let retained: Vec<_> = (base + 1..=540).filter(|seq| seq % 4 != 0).collect();
        let skipped = retained.len().saturating_sub(256);
        assert_eq!(skipped > 0, size == 230);
        let samples: Vec<_> = rx.try_iter().map(|sample| sample.timing_json()).collect();
        assert_eq!(samples.len(), retained.len() - skipped);
        for (i, (record, seq)) in samples.iter().zip(&retained[skipped..]).enumerate() {
            assert_eq!(record["seq"], *seq);
            assert_eq!(record["dropped_before"], if i == 0 { skipped } else { 0 });
        }
    }
}

#[tokio::test]
async fn capture_timing_does_not_leak_rollbacks_or_block_on_a_full_queue() {
    use std::sync::mpsc::sync_channel;
    let root = tempfile::tempdir().expect("journal directory");
    let mut journal = open(root.path(), DEFAULT_RETENTION).await;
    journal
        .enable(GENERATION, BASIC, 1)
        .await
        .expect("enable group");
    let (tx, rx) = sync_channel(1);
    journal.timing = Some(timing::Reporter::new(tx));
    let append = |items| {
        journal.append_batch(
            GENERATION,
            BASIC,
            items,
            UtcTimestamp::now(),
            Some(timing::Batch::new(false, None, None)),
        )
    };
    let mut bad = added(2, "do not persist");
    bad.source = Some("x".repeat(257));
    assert!(append(vec![added(1, "roll back"), bad]).await.is_err());
    assert!(rx.try_recv().is_err());
    assert!(page(&journal, BASIC, None, 10).await.entries.is_empty());

    let mut one = added(1, "sensitive fixture");
    one.source = Some("added:1".into());
    let mut replay = added(1, "redelivery");
    replay.source = Some("added:1".into());
    append(vec![one, replay, edit("edit", "edit"), added(2, "second")])
        .await
        .expect("full diagnostic queue");
    assert_eq!(page(&journal, BASIC, None, 10).await.entries.len(), 3);
    let first = rx.try_recv().expect("first timing").timing_json();
    assert_eq!(first["seq"], 1);
    assert_eq!(first["dropped_before"], 0);
    append(vec![added(3, "third")])
        .await
        .expect("continue recording");
    let next = rx.try_recv().expect("next timing").timing_json();
    assert_eq!(next["seq"], 4);
    assert_eq!(next["dropped_before"], 1);
    drop(rx);
    append(vec![added(4, "unavailable sink")])
        .await
        .expect("record without writer");
    assert_eq!(page(&journal, BASIC, None, 10).await.entries.len(), 5);
}
