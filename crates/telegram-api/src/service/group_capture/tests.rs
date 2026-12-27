use super::fixture::{frame, message, peer, update};
use super::*;
use crate::contracts::groups::{Author, AuthorKind};
use crate::service::group_journal::{PageResult, Retention};
use telegram_core::test_helpers::{raw_tl_message, raw_tl_user};

#[path = "sender_tests.rs"]
mod sender_tests;
#[path = "session_sender_tests.rs"]
mod session_sender_tests;

const FIRST: RecordingStart = RecordingStart {
    epoch: 1,
    pts: 0,
    started_at: None,
};
const RESUMED: RecordingStart = RecordingStart {
    epoch: 3,
    pts: 2,
    started_at: None,
};
const CHAT: GroupRef = GroupRef::Chat(42);
const SUPERGROUP: GroupRef = GroupRef::Supergroup(42);
const GENERATION: &str = "test-generation";

fn reply(parent_peer: Option<tl::enums::Peer>) -> tl::enums::MessageReplyHeader {
    tl::types::MessageReplyHeader {
        reply_to_scheduled: false,
        forum_topic: false,
        quote: false,
        reply_to_ephemeral: false,
        reply_to_msg_id: Some(75),
        reply_to_peer_id: parent_peer,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        todo_item_id: None,
        poll_option: None,
        quote_rich: None,
    }
    .into()
}

async fn fixture() -> (tempfile::TempDir, Arc<GroupJournal>, Capture) {
    let root = tempfile::tempdir().expect("private journal fixture");
    let journal = Arc::new(
        GroupJournal::open(
            root.path(),
            Retention {
                seconds: 86_400,
                bytes: 1024 * 1024,
            },
        )
        .await
        .expect("open journal"),
    );
    let capture = Capture::new(
        Arc::clone(&journal),
        GENERATION.to_owned(),
        [(CHAT, FIRST), (SUPERGROUP, FIRST)].into(),
        [CHAT, SUPERGROUP].into(),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
    );
    capture.started().await.expect("start group capture");
    (root, journal, capture)
}

async fn page(journal: &GroupJournal, group: GroupRef) -> crate::contracts::groups::Page {
    match journal
        .page(GENERATION, "test-owner", &group.to_string(), None, 100)
        .await
        .expect("read capture journal")
    {
        PageResult::Page(page) => page,
        _ => panic!("fixture expected a page"),
    }
}

#[tokio::test]
async fn captures_both_peer_namespaces_with_distinct_same_second_edits() {
    let (_root, journal, capture) = fixture().await;
    let author = raw_tl_user(5, Some("Test"), Some("Driver"), Some("driver")).into();

    for group in [CHAT, SUPERGROUP] {
        let mut first = message(group, 104, "first");
        first.reply_to = Some(reply(None));
        let mut external = message(group, 105, "external");
        let other_group = if group == CHAT { SUPERGROUP } else { CHAT };
        external.reply_to = Some(reply(Some(peer(other_group))));
        let mut edit = first.clone();
        edit.edit_date = Some(1_700_000_001);
        edit.message = "second".into();
        let mut last = edit.clone();
        last.message = "last".into();
        let deletion = match group {
            GroupRef::Chat(_) => tl::types::UpdateDeleteMessages {
                messages: vec![104],
                pts: 5,
                pts_count: 1,
            }
            .into(),
            GroupRef::Supergroup(channel_id) => tl::types::UpdateDeleteChannelMessages {
                channel_id,
                messages: vec![104],
                pts: 5,
                pts_count: 1,
            }
            .into(),
        };
        let updates = [
            frame(update(first, group, 1, false)),
            frame(update(external, group, 2, false)),
            frame(update(edit, group, 3, true)),
            frame(update(last, group, 4, true)),
            frame(deletion),
        ];
        capture
            .observe(&updates, std::slice::from_ref(&author), &[], false)
            .await
            .expect("record updates");
        capture
            .observe(&updates, std::slice::from_ref(&author), &[], false)
            .await
            .expect("replayed updates deduplicate");

        let entries = page(&journal, group).await.entries;
        assert_eq!(entries.len(), 5);
        assert!(matches!(&entries[0].change, Change::Added {
            message_id, reply_kind: ReplyKind::Local, reply_to_message_id: Some(parent),
            author: Author {kind: AuthorKind::User, user_id: Some(author_id), display_name: Some(name), ..}, ..
        } if message_id == "104" && parent == "75" && author_id == "5" && name == "Test Driver"));
        assert!(matches!(
            &entries[1].change,
            Change::Added {
                reply_kind: ReplyKind::Unavailable,
                reply_to_message_id: None,
                ..
            }
        ));
        assert!(
            matches!(&entries[2].change, Change::Edited { text, edited_at, .. } if text == "second" && edited_at == "2023-11-14T22:13:21Z")
        );
        assert!(
            matches!(&entries[3].change, Change::Edited { text, edited_at, .. } if text == "last" && edited_at == "2023-11-14T22:13:21Z")
        );
        assert!(
            matches!(&entries[4].change, Change::Deleted { message_id, deleted_at } if message_id == "104" && deleted_at == &entries[4].observed_at)
        );
    }
}

#[tokio::test]
async fn filters_private_codes_and_captioned_media_before_journaling() {
    let (_root, journal, capture) = fixture().await;
    let mut private = message(CHAT, 1, "synthetic private code 4123");
    private.peer_id = tl::types::PeerUser { user_id: 99 }.into();
    let mut photo = message(CHAT, 2, "synthetic caption");
    photo.media = Some(
        tl::types::MessageMediaPhoto {
            spoiler: false,
            live_photo: false,
            photo: None,
            ttl_seconds: None,
            video: None,
        }
        .into(),
    );
    let mut voice = message(SUPERGROUP, 3, "synthetic voice caption");
    voice.media = Some(
        tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: true,
            document: None,
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        }
        .into(),
    );
    let service = tl::types::UpdateNewChannelMessage {
        message: raw_tl_message(4, 1_700_000_000, 42),
        pts: 2,
        pts_count: 1,
    };
    let deletion = tl::types::UpdateDeleteMessages {
        messages: vec![1, 2],
        pts: 4,
        pts_count: 2,
    };
    let updates = [
        frame(update(private, CHAT, 1, false)),
        frame(update(photo, CHAT, 2, false)),
        frame(update(voice, SUPERGROUP, 1, false)),
        frame(service.into()),
        frame(deletion.into()),
        frame(
            tl::types::UpdateDeleteChannelMessages {
                channel_id: 42,
                messages: vec![3, 4],
                pts: 4,
                pts_count: 2,
            }
            .into(),
        ),
    ];
    capture
        .observe(&updates, &[], &[], false)
        .await
        .expect("handle excluded updates");
    assert!(page(&journal, CHAT).await.entries.is_empty());
    assert!(page(&journal, SUPERGROUP).await.entries.is_empty());
}

#[tokio::test]
async fn unattributed_common_deletion_has_no_guessed_target() {
    let (_root, journal, capture) = fixture().await;
    let deletion = tl::types::UpdateDeleteMessages {
        messages: vec![692],
        pts: 1,
        pts_count: 1,
    };
    capture
        .observe(&[frame(deletion.into())], &[], &[], false)
        .await
        .expect("persist coverage gap");
    let entries = page(&journal, CHAT).await.entries;
    assert_eq!(entries.len(), 1);
    assert!(matches!(
        entries[0].change,
        Change::Gap {
            reason: GapReason::AmbiguousUpdate
        }
    ));
    assert!(page(&journal, SUPERGROUP).await.entries.is_empty());
}

#[tokio::test]
async fn new_stream_skips_startup_history_and_replacement_preserves_failure_marker() {
    let (_root, journal, capture) = fixture().await;
    let older = [frame(update(
        message(CHAT, 10, "historical"),
        CHAT,
        0,
        false,
    ))];
    capture
        .observe(&older, &[], &[], true)
        .await
        .expect("ignore newly enabled group history during startup");
    assert_eq!(page(&journal, CHAT).await.base_seq, "0");
    assert!(page(&journal, CHAT).await.entries.is_empty());

    let live = [frame(update(message(CHAT, 11, "live"), CHAT, 2, false))];
    capture
        .observe(&live, &[], &[], false)
        .await
        .expect("journal a live update");

    // The service preserves this indication across reader lifetimes when its
    // journal could not accept the failure marker.
    let pending = Arc::new(AtomicBool::new(true));
    let replacement = Capture::new(
        Arc::clone(&journal),
        GENERATION.to_owned(),
        [(CHAT, FIRST)].into(),
        [CHAT].into(),
        Arc::new(Notify::new()),
        Arc::clone(&pending),
    );
    replacement.started().await.expect("replace capture reader");
    replacement
        .observe(&live, &[], &[], true)
        .await
        .expect("process duplicate replay");
    assert!(!pending.load(Ordering::Acquire));

    let entries = page(&journal, CHAT).await.entries;
    assert_eq!(entries.len(), 2);
    assert!(matches!(&entries[0].change, Change::Added { text, .. } if text == "live"));
    assert!(matches!(
        entries[1].change,
        Change::Gap {
            reason: GapReason::JournalFailure
        }
    ));
}

#[tokio::test]
async fn live_membership_loss_blocks_capture_until_join_is_confirmed() {
    let (_root, journal, capture) = fixture().await;
    assert!(capture.is_monitoring());
    let mut raw = telegram_core::test_helpers::raw_tl_channel(42, "Fixture", None);
    raw.broadcast = false;
    raw.megagroup = true;
    raw.left = true;
    let updates = [frame(update(
        message(SUPERGROUP, 1, "while unjoined"),
        SUPERGROUP,
        1,
        false,
    ))];
    let basic_left = tl::types::ChatForbidden {
        id: 42,
        title: "Basic fixture".into(),
    };
    capture
        .observe_socket_membership(&[raw.clone().into(), basic_left.into()])
        .await
        .expect("record lost coverage even before update sequencing");
    assert!(!capture.is_monitoring());
    capture
        .observe(&updates, &[], &[], false)
        .await
        .expect("skip unjoined group");
    capture
        .membership_lost(42)
        .await
        .expect("repeat negative evidence is idempotent");

    raw.left = false;
    let updates = [frame(update(
        message(SUPERGROUP, 2, "after rejoin"),
        SUPERGROUP,
        2,
        false,
    ))];
    capture
        .observe(&updates, &[], &[raw.into()], false)
        .await
        .expect("capture after confirmed rejoin");
    assert!(capture.is_monitoring());

    let entries = page(&journal, SUPERGROUP).await.entries;
    assert_eq!(entries.len(), 2);
    assert!(matches!(
        entries[0].change,
        Change::Gap {
            reason: GapReason::UpstreamDisconnect
        }
    ));
    assert!(matches!(&entries[1].change, Change::Added { text, .. } if text == "after rejoin"));
}

#[tokio::test]
async fn membership_refresh_is_bounded_and_discards_stale_results() {
    let (_root, journal, capture) = fixture().await;
    tokio::time::pause();
    capture
        .refresh_memberships(async { panic!("capture already checked membership at startup") })
        .await
        .expect("recent lookup bypasses polling");

    tokio::time::advance(Duration::from_secs(60)).await;
    capture
        .refresh_memberships(async {
            capture
                .membership_lost(42)
                .await
                .expect("newer authoritative membership loss");
            [CHAT, SUPERGROUP].into()
        })
        .await
        .expect("ignore stale membership result");
    let while_unjoined = [frame(update(
        message(SUPERGROUP, 7, "was not a member"),
        SUPERGROUP,
        1,
        false,
    ))];
    capture
        .observe(&while_unjoined, &[], &[], false)
        .await
        .expect("keep refusing capture after stale probe");
    assert_eq!(page(&journal, SUPERGROUP).await.entries.len(), 1);

    capture
        .refresh_memberships(async { panic!("a stale result still used a lookup attempt") })
        .await
        .expect("avoid immediate probing after stale result");

    tokio::time::advance(Duration::from_secs(60)).await;
    capture
        .refresh_memberships(async { [SUPERGROUP].into() })
        .await
        .expect("refresh joined set");
    let live = [frame(update(
        message(SUPERGROUP, 8, "joined again"),
        SUPERGROUP,
        2,
        false,
    ))];
    capture
        .observe(&live, &[], &[], false)
        .await
        .expect("capture after successful probe");
    assert_eq!(page(&journal, SUPERGROUP).await.entries.len(), 2);
    assert!(
        matches!(page(&journal, CHAT).await.entries.as_slice(), [entry]
        if matches!(entry.change, Change::Gap { reason: GapReason::UpstreamDisconnect }))
    );
}

#[tokio::test]
async fn membership_loss_stops_capture_even_when_its_gap_cannot_be_written() {
    let (_root, journal, capture) = fixture().await;
    journal
        .retire(GENERATION)
        .await
        .expect("simulate a journal refusing writes for this generation");

    let basic_left = tl::types::ChatForbidden {
        id: 42,
        title: "Basic fixture".into(),
    };
    let channel_left = tl::types::ChannelForbidden {
        broadcast: false,
        megagroup: true,
        monoforum: false,
        id: 42,
        access_hash: 1,
        title: "Supergroup fixture".into(),
        until_date: None,
    };
    assert!(
        capture
            .observe_socket_membership(&[basic_left.into(), channel_left.into()])
            .await
            .is_err()
    );
    assert!(!capture.is_monitoring());
    assert!(capture.pending_journal_gap.load(Ordering::Acquire));
}

#[tokio::test]
async fn synthetic_edited_snapshot_does_not_invent_original_text() {
    let (_root, journal, capture) = fixture().await;
    let observed_add = frame(update(message(CHAT, 21, "original"), CHAT, 1, false));
    capture
        .observe(&[observed_add], &[], &[], false)
        .await
        .expect("journal independently observed original");

    let mut edited_snapshot = message(CHAT, 21, "snapshot of an observed original");
    edited_snapshot.edit_date = Some(1_700_000_001);
    let mut unseen_snapshot = message(CHAT, 22, "snapshot of a missing original");
    unseen_snapshot.edit_date = edited_snapshot.edit_date;
    let observed_edit = unseen_snapshot.clone();
    let recovered = [
        frame(update(edited_snapshot, CHAT, 0, false)),
        frame(update(unseen_snapshot, CHAT, 0, false)),
        frame(update(observed_edit, CHAT, 2, true)),
        frame(
            tl::types::UpdateDeleteMessages {
                messages: vec![22],
                pts: 3,
                pts_count: 1,
            }
            .into(),
        ),
    ];
    for _ in 0..2 {
        capture
            .observe_from(
                &recovered,
                &[],
                &[],
                false,
                Some(DifferenceStart::Common(1)),
            )
            .await
            .expect("journal replay without copying the edited snapshot into an add");
    }
    let entries = page(&journal, CHAT).await.entries;
    assert_eq!(entries.len(), 4);
    assert!(matches!(&entries[0].change, Change::Added { text, .. } if text == "original"));
    assert!(matches!(
        &entries[1].change,
        Change::Gap {
            reason: GapReason::UpstreamDisconnect
        }
    ));
    assert!(
        matches!(&entries[2].change, Change::Edited { text, .. } if text == "snapshot of a missing original")
    );
    assert!(matches!(&entries[3].change, Change::Deleted { message_id, .. } if message_id == "22"));
}

#[tokio::test]
async fn stopping_one_group_preserves_other_capture_and_restart_skips_the_disabled_interval() {
    let (_root, journal, capture) = fixture().await;
    let observe = async |capture: &Capture, group, id, text, recovering| {
        capture
            .observe(
                &[frame(update(message(group, id, text), group, id, false))],
                &[],
                &[],
                recovering,
            )
            .await
            .expect("observe message");
    };
    observe(&capture, CHAT, 1, "before stop", false).await;
    capture
        .replace_selection([(SUPERGROUP, FIRST)].into(), HashSet::new(), None, async {
            Ok(())
        })
        .await
        .expect("stop the basic group");
    observe(&capture, CHAT, 2, "while disabled", false).await;
    observe(&capture, SUPERGROUP, 2, "continues", false).await;
    assert_eq!(page(&journal, CHAT).await.entries.len(), 1);
    assert_eq!(page(&journal, SUPERGROUP).await.entries.len(), 1);

    capture
        .replace_selection(
            [(CHAT, RESUMED), (SUPERGROUP, FIRST)].into(),
            [CHAT].into(),
            None,
            async { Ok(()) },
        )
        .await
        .expect("opt back in");
    capture
        .started()
        .await
        .expect("record new consent boundary");
    // A crash with stale Telegram positions must still suppress old differences.
    let restart = || {
        Capture::new(
            Arc::clone(&journal),
            GENERATION.into(),
            [(CHAT, RESUMED)].into(),
            [CHAT].into(),
            Arc::new(Notify::new()),
            Arc::new(AtomicBool::new(false)),
        )
    };
    let first = restart();
    first.started().await.unwrap();
    observe(&first, CHAT, 2, "while disabled", true).await;
    observe(&first, CHAT, 3, "live after resume", false).await;
    let second = restart();
    second.started().await.unwrap();
    observe(&second, CHAT, 2, "while disabled", true).await;
    observe(&second, CHAT, 4, "new live checkpoint", false).await;
    let third = restart();
    third.started().await.unwrap();
    observe(&third, CHAT, 5, "during continuous recording", true).await;
    let texts: Vec<_> = page(&journal, CHAT)
        .await
        .entries
        .into_iter()
        .filter_map(|entry| match entry.change {
            Change::Added { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            "before stop",
            "live after resume",
            "new live checkpoint",
            "during continuous recording"
        ]
    );
}

#[tokio::test]
async fn resumed_supergroup_rejects_delayed_differences_from_before_consent() {
    let (_root, journal, capture) = fixture().await;
    capture
        .replace_selection([(CHAT, FIRST)].into(), HashSet::new(), None, async {
            Ok(())
        })
        .await
        .unwrap();
    let current = RecordingStart {
        epoch: 3,
        pts: 100,
        started_at: None,
    };
    capture
        .replace_selection(
            [(CHAT, FIRST), (SUPERGROUP, current)].into(),
            [SUPERGROUP].into(),
            None,
            async { Ok(()) },
        )
        .await
        .unwrap();
    capture.started().await.unwrap();
    capture
        .observe(
            &[frame(update(
                message(CHAT, 1, "unrelated live event"),
                CHAT,
                20,
                false,
            ))],
            &[],
            &[],
            false,
        )
        .await
        .unwrap();

    let observe = async |pts, id, start| {
        capture
            .observe_from(
                &[frame(update(
                    message(SUPERGROUP, id, "snapshot"),
                    SUPERGROUP,
                    pts,
                    false,
                ))],
                &[],
                &[],
                false,
                Some(start),
            )
            .await
            .unwrap();
    };
    let old = DifferenceStart::Channel { id: 42, pts: 40 };
    observe(70, 2, old).await;
    observe(0, 3, old).await;
    observe(0, 4, DifferenceStart::Common(150)).await;
    observe(0, 5, DifferenceStart::Channel { id: 7, pts: 130 }).await;
    observe(101, 6, old).await;
    observe(0, 7, DifferenceStart::Channel { id: 42, pts: 100 }).await;
    let ids: Vec<_> = page(&journal, SUPERGROUP)
        .await
        .entries
        .into_iter()
        .filter_map(|entry| match entry.change {
            Change::Added { message_id, .. } => Some(message_id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["6", "7"]);
}

#[tokio::test]
async fn keepalive_tracks_confirmed_recording_per_account_across_restore_and_warm_changes() {
    let (_root, journal, _) = fixture().await;
    let account = |generation: &str, selected, joined, control: &HomeKeepalive| {
        Capture::new(
            Arc::clone(&journal),
            generation.to_owned(),
            selected,
            joined,
            Arc::new(Notify::new()),
            Arc::new(AtomicBool::new(false)),
        )
        .with_keepalive(control.clone(), 5)
    };

    let restored = HomeKeepalive::new(None);
    let first = account(
        GENERATION,
        [(CHAT, FIRST), (SUPERGROUP, FIRST)].into(),
        [CHAT, SUPERGROUP].into(),
        &restored,
    );
    let warm = HomeKeepalive::new(None);
    let second = account("other", HashMap::new(), HashSet::new(), &warm);
    let unconfirmed = HomeKeepalive::new(None);
    let pending = account(
        "pending",
        [(CHAT, FIRST)].into(),
        HashSet::new(),
        &unconfirmed,
    );
    pending
        .started()
        .await
        .expect("await membership confirmation");
    assert_eq!(unconfirmed.interval_seconds(), 60);
    first.started().await.expect("restore recordings");
    assert_eq!(restored.interval_seconds(), 5);
    assert_eq!(warm.interval_seconds(), 60);
    first.membership_lost(42).await.expect("chat still active");
    assert_eq!(restored.interval_seconds(), 5);

    let select = |persist| {
        second.replace_selection(
            [(SUPERGROUP, FIRST)].into(),
            [SUPERGROUP].into(),
            None,
            std::future::ready(persist),
        )
    };
    assert!(select(Err(StorageError::Conflict)).await.is_err());
    assert_eq!(warm.interval_seconds(), 60);
    select(Ok(())).await.expect("commit consent");
    second.started().await.expect("start on warm account");
    assert_eq!(warm.interval_seconds(), 5);
    first
        .replace_selection(HashMap::new(), HashSet::new(), None, async { Ok(()) })
        .await
        .expect("remove last recording");
    assert_eq!(restored.interval_seconds(), 60);
    assert_eq!(warm.interval_seconds(), 5);
    second
        .membership_lost(42)
        .await
        .expect("suspend last recording");
    assert_eq!(warm.interval_seconds(), 60);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    second
        .refresh_memberships(async { [SUPERGROUP].into() })
        .await
        .expect("confirmed rejoin");
    assert_eq!(warm.interval_seconds(), 5);
}

#[tokio::test]
async fn last_membership_loss_before_reader_start_releases_account() {
    let (_root, _journal, capture) = fixture().await;
    let control = HomeKeepalive::new(None);
    let capture = capture.with_keepalive(control.clone(), 5);
    capture
        .replace_selection(HashMap::new(), HashSet::new(), None, async { Ok(()) })
        .await
        .expect("stop all recording");
    capture
        .replace_selection(
            [(SUPERGROUP, RESUMED)].into(),
            [SUPERGROUP].into(),
            None,
            async { Ok(()) },
        )
        .await
        .expect("select a joined group on a warm account");
    assert!(capture.is_monitoring());
    assert_eq!(control.interval_seconds(), 5);
    capture
        .membership_lost(42)
        .await
        .expect("loss before activation");
    assert!(!capture.is_monitoring());
    assert_eq!(control.interval_seconds(), 60);
}

#[tokio::test]
async fn membership_loss_before_reader_reconfiguration_cancels_a_queued_activation() {
    let (_root, journal, capture) = fixture().await;
    capture
        .replace_selection([(CHAT, FIRST)].into(), HashSet::new(), None, async {
            Ok(())
        })
        .await
        .unwrap();
    capture
        .replace_selection(
            [(CHAT, FIRST), (SUPERGROUP, RESUMED)].into(),
            [SUPERGROUP].into(),
            None,
            async { Ok(()) },
        )
        .await
        .unwrap();
    capture.membership_lost(42).await.unwrap();
    capture.started().await.unwrap();
    capture
        .observe(
            &[frame(update(
                message(SUPERGROUP, 7, "after leaving"),
                SUPERGROUP,
                40,
                false,
            ))],
            &[],
            &[],
            false,
        )
        .await
        .unwrap();
    assert!(page(&journal, SUPERGROUP).await.entries.is_empty());
}

#[tokio::test]
async fn opt_in_uses_the_sampled_head_and_reports_coverage_already_passed_by_the_reader() {
    let (_root, journal, _) = fixture().await;
    let channel = GroupRef::Supergroup(73);
    let capture = Capture::new(
        journal.clone(),
        GENERATION.into(),
        [(
            channel,
            RecordingStart {
                epoch: 1,
                pts: 100,
                started_at: None,
            },
        )]
        .into(),
        [channel].into(),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
    );
    let starts = capture.channel_updates().unwrap();
    assert_eq!(
        starts.borrow().as_deref().unwrap(),
        &[ChannelCheckpoint { id: 73, pts: 100 }]
    );
    capture
        .started_at(&ReaderCheckpoint {
            channels: vec![ChannelCheckpoint { id: 73, pts: 105 }],
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        matches!(page(&journal, channel).await.entries.as_slice(), [entry]
        if matches!(entry.change, Change::Gap {reason: GapReason::UpstreamDisconnect}))
    );
}

#[tokio::test]
async fn newer_membership_loss_invalidates_in_flight_consent_probes_before_commit() {
    let (_root, _journal, capture) = fixture().await;
    let before = capture.membership_losses().await;
    capture.membership_lost(73).await.unwrap();
    let result = capture
        .replace_selection(
            [(GroupRef::Supergroup(73), FIRST)].into(),
            [GroupRef::Supergroup(73)].into(),
            Some(before),
            async { panic!("stale evidence cannot persist consent") },
        )
        .await;
    assert!(matches!(result, Err(StorageError::Conflict)));
}

#[tokio::test]
async fn capture_timing_is_opt_in() {
    const CHILD: &str = "CONNECTOR_TEST_CAPTURE_TIMING";
    if let Some(value) = std::env::var_os(CHILD) {
        let (_dir, _journal, capture) = fixture().await;
        assert_eq!(capture.wants_receipt(), value == "enabled");
        return;
    }
    for value in ["disabled", "enabled"] {
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
        cmd.args([
            "--exact",
            "service::group_capture::tests::capture_timing_is_opt_in",
        ])
        .env(CHILD, value)
        .env_remove("TELEGRAM_API_CAPTURE_TIMING");
        if value == "enabled" {
            cmd.env("TELEGRAM_API_CAPTURE_TIMING", "1");
        }
        let child = cmd.output().expect("run isolated journal fixture");
        assert!(child.status.success());
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    }
}

#[tokio::test]
async fn live_and_recovery_timing_do_not_share_socket_timestamps() {
    use crate::service::group_journal::timing::Reporter;
    use telegram_core::streams::{ReceiptTime, UpdateReceipt};

    let dir = tempfile::tempdir().expect("private root");
    let mut journal = GroupJournal::open(
        dir.path(),
        Retention {
            seconds: 86400,
            bytes: 1024 * 1024,
        },
    )
    .await
    .expect("journal");
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    journal.timing = Some(Reporter::new(tx));
    let journal = Arc::new(journal);
    let capture = Capture::new(
        Arc::clone(&journal),
        GENERATION.to_owned(),
        [(CHAT, FIRST), (SUPERGROUP, FIRST)].into(),
        [CHAT, SUPERGROUP].into(),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
    );
    capture.started().await.expect("activate");
    let utc = UtcTimestamp::from_unix_seconds(1_700_000_004).expect("fixture receipt");
    let monotonic = std::time::Instant::now();
    let socket = ReceiptTime {
        utc,
        monotonic: monotonic - Duration::from_millis(18),
    };
    let dequeued = ReceiptTime {
        utc: utc.checked_add(Duration::from_millis(15)).expect("clock"),
        monotonic: monotonic - Duration::from_millis(3),
    };
    for (i, (group, start, recovering, stamp, source)) in [
        (CHAT, None, false, Some(socket), "live"),
        (CHAT, None, false, None, "live"),
        (
            CHAT,
            Some(DifferenceStart::Common(0)),
            true,
            Some(socket),
            "common_difference",
        ),
        (
            SUPERGROUP,
            Some(DifferenceStart::Channel { id: 42, pts: 0 }),
            false,
            Some(socket),
            "channel_difference",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = i as i32 + 1;
        let batch = [frame(update(
            message(group, id, "private example"),
            group,
            id,
            false,
        ))];
        capture
            .observe_received(
                &batch,
                &[],
                &[],
                recovering,
                start,
                Some(UpdateReceipt {
                    socket_read: stamp,
                    dequeued,
                }),
            )
            .await
            .expect("capture");
        let record = rx.try_recv().expect("committed sample").timing_json();
        let output = record.to_string();
        for private in [
            "private example",
            "chat:42",
            "supergroup:42",
            GENERATION,
            "message_id",
            "user_id",
            "cursor",
            "display_name",
            "author",
        ] {
            assert!(!output.contains(private), "sensitive value in diagnostic");
        }
        assert_eq!(record["event"], "group_capture_timing");
        assert!(record["stream"].as_str().is_some_and(|s| s.len() == 16));
        assert!(record["append_to_insert_us"].is_number());
        assert!(record["insert_to_commit_us"].is_number());
        assert_eq!(record["source"], source);
        assert_eq!(record["recovering"], recovering);
        let saved = page(&journal, group).await.entries.pop().expect("entry");
        assert_eq!(record["observed_at"], saved.observed_at);
        assert_eq!(
            record["seq"].as_i64().expect("sequence").to_string(),
            saved.seq
        );
        if start.is_none() {
            assert_eq!(record["posted_to_dequeue_ms"], 4015);
            assert!(
                record["dequeue_to_append_us"]
                    .as_u64()
                    .is_some_and(|n| n >= 3000)
            );
        } else {
            assert!(record["dequeued_at"].is_null());
        }
        if i == 0 {
            assert_eq!(record["posted_to_socket_ms"], 4000);
            assert_eq!(record["socket_to_dequeue_us"], 15000);
        } else {
            assert!(record["socket_to_dequeue_us"].is_null());
            assert!(record["socket_read_at"].is_null());
        }
    }
}
