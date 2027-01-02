use super::*;
use crate::telegram::client::client_fixture::stalled_client;
use crate::telegram::client::metadata_fixture::group_dialog;
use crate::test_helpers::{raw_tl_channel, raw_tl_message};
use grammers_client::InvocationError;
use grammers_client::tl::{self, Serializable as _};
use grammers_mtsender::RpcError;
use grammers_session::Session as _;

fn group(id: i64) -> tl::types::Channel {
    let mut row = raw_tl_channel(id, "Synthetic", None);
    row.megagroup = true;
    row.broadcast = false;
    row.access_hash = Some(id + 1000);
    row
}

fn list(folder: i32) -> tl::functions::messages::GetDialogs {
    tl::functions::messages::GetDialogs {
        exclude_pinned: false,
        folder_id: Some(folder),
        offset_date: 0,
        offset_id: 0,
        offset_peer: tl::enums::InputPeer::Empty,
        limit: 100,
        hash: 0,
    }
}

fn page(ids: &[i64], chats: Vec<tl::enums::Chat>) -> Vec<u8> {
    let page: tl::enums::messages::Dialogs = tl::types::messages::Dialogs {
        dialogs: ids.iter().copied().map(group_dialog).collect(),
        chats,
        messages: vec![],
        users: vec![],
    }
    .into();
    page.to_bytes()
}

fn get(id: i64, access_hash: i64) -> Vec<u8> {
    tl::functions::channels::GetChannels {
        id: vec![
            tl::types::InputChannel {
                channel_id: id,
                access_hash,
            }
            .into(),
        ],
    }
    .to_bytes()
}

fn response(channel: tl::types::Channel) -> Vec<u8> {
    let chats: tl::enums::messages::Chats = tl::types::messages::Chats {
        chats: vec![channel.into()],
    }
    .into();
    chats.to_bytes()
}

fn rpc(code: i32, name: &str) -> InvocationError {
    InvocationError::Rpc(RpcError {
        code,
        name: name.into(),
        value: Some(12),
        caused_by: None,
    })
}

#[tokio::test]
async fn cold_lookup_shares_pages_and_rechecks_only_the_exact_main_and_archived_groups() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    script.expect(get(42, 0), Err(rpc(400, "CHANNEL_INVALID")));
    assert_eq!(
        client
            .supergroup_membership_evidence(42, None, async || Ok(()))
            .await
            .unwrap(),
        Evidence::UnresolvedPeer
    );
    let first: tl::enums::messages::Dialogs = tl::types::messages::DialogsSlice {
        count: 5,
        dialogs: vec![group_dialog(90)],
        messages: vec![raw_tl_message(7, 1200, 90)],
        chats: vec![group(90).into(), group(44).into()],
        users: vec![],
    }
    .into();
    script.expect(list(0).to_bytes(), Ok(first.to_bytes()));
    let second = tl::functions::messages::GetDialogs {
        exclude_pinned: true,
        offset_date: 1200,
        offset_id: 7,
        offset_peer: tl::types::InputPeerChannel {
            channel_id: 90,
            access_hash: 1090,
        }
        .into(),
        ..list(0)
    };
    script.expect(second.to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    script.expect(list(1).to_bytes(), Ok(page(&[43], vec![group(43).into()])));
    script.expect(get(42, 1042), Ok(response(group(42))));
    script.expect(get(43, 1043), Ok(response(group(43))));
    let mut calls = 0;
    let rows = client
        .discover_group_memberships(&[42, 43, 44], || {
            calls += 1;
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert_eq!(
        rows.into_iter().collect::<Result<Vec<_>, _>>().unwrap(),
        [Evidence::Member, Evidence::Member, Evidence::UnresolvedPeer]
    );
    assert_eq!(calls, 5);
    assert!(script.is_empty());
    for id in [42, 43, 44, 90] {
        assert!(
            client
                .session
                .peer_ref(PeerId::channel(id).unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn stale_or_conflicting_dialogs_cannot_certify_membership_or_absence() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut min = group(42);
    min.min = true;
    let mut wrong = group(43);
    wrong.broadcast = true;
    let mut absent = group(44);
    absent.access_hash = None;
    let forbidden = tl::types::ChannelForbidden {
        id: 45,
        access_hash: 1045,
        title: "Synthetic".into(),
        broadcast: false,
        megagroup: true,
        monoforum: false,
        until_date: None,
    };
    let ids = [42, 43, 44, 45, 46, 47, 48, 49];
    script.expect(
        list(0).to_bytes(),
        Ok(page(
            &ids,
            vec![
                min.into(),
                wrong.into(),
                absent.into(),
                forbidden.into(),
                group(46).into(),
                group(46).into(),
                group(47).into(),
                group(48).into(),
                group(49).into(),
            ],
        )),
    );
    let mut changed = group(47);
    changed.left = true;
    script.expect(get(47, 1047), Ok(response(changed)));
    script.expect(get(48, 1048), Ok(response(group(99))));
    script.expect(get(49, 1049), Err(rpc(400, "CHANNEL_INVALID")));
    let rows = client
        .discover_group_memberships(&ids, async || Ok(()))
        .await
        .unwrap();
    assert_eq!(rows.len(), ids.len());
    for row in rows {
        assert!(!matches!(
            row.unwrap(),
            Evidence::Member | Evidence::NotMember
        ));
    }
    assert!(script.is_empty());
}

#[tokio::test]
async fn only_consistent_full_group_rows_confirm_a_negative_and_errors_are_local() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut left = group(42);
    left.left = true;
    let mut stale = group(45);
    stale.access_hash = Some(23);
    script.expect(
        list(0).to_bytes(),
        Ok(page(
            &[42, 43, 44, 45, 46],
            vec![
                left.clone().into(),
                group(43).into(),
                group(44).into(),
                group(45).into(),
                group(46).into(),
            ],
        )),
    );
    script.expect(get(42, 1042), Ok(response(left)));
    script.expect(get(43, 1043), Err(rpc(400, "CHANNEL_PRIVATE")));
    script.expect(get(44, 1044), Err(rpc(500, "INTERNAL")));
    script.expect(get(45, 1045), Ok(response(stale)));
    script.expect(get(46, 1046), Ok(response(group(46))));
    let result = client
        .discover_group_memberships(&[42, 43, 44, 45, 46], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(
        result.as_slice(),
        [
            Ok(Evidence::NotMember),
            Ok(Evidence::AccessDenied),
            Err(Error::TelegramApi(_)),
            Ok(Evidence::Inconclusive),
            Ok(Evidence::Member)
        ]
    ));
    assert!(script.is_empty());
}

#[tokio::test]
async fn missing_and_unrelated_peers_including_same_number_in_other_namespaces_are_not_groups() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let Dialog::Dialog(mut chat) = group_dialog(42) else {
        unreachable!()
    };
    chat.peer = tl::types::PeerChat { chat_id: 42 }.into();
    let mut user = chat.clone();
    user.peer = tl::types::PeerUser { user_id: 42 }.into();
    let folder = tl::types::DialogFolder {
        pinned: true,
        folder: tl::types::Folder {
            autofill_new_broadcasts: false,
            autofill_public_groups: false,
            autofill_new_correspondents: false,
            id: 1,
            title: String::new(),
            photo: None,
        }
        .into(),
        peer: tl::types::PeerChannel { channel_id: 42 }.into(),
        top_message: 0,
        unread_muted_peers_count: 0,
        unread_unmuted_peers_count: 0,
        unread_muted_messages_count: 0,
        unread_unmuted_messages_count: 0,
    };
    let reply: Dialogs = tl::types::messages::Dialogs {
        dialogs: vec![user.into(), chat.into(), folder.into()],
        chats: vec![group(42).into()],
        users: vec![],
        messages: vec![raw_tl_message(7, 1200, 42)],
    }
    .into();
    script.expect(list(0).to_bytes(), Ok(reply.to_bytes()));
    script.expect(list(1).to_bytes(), Ok(page(&[], vec![])));
    let rows = client
        .discover_group_memberships(&[42], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(rows.as_slice(), [Ok(Evidence::UnresolvedPeer)]));
    assert!(script.is_empty());
}

#[tokio::test]
async fn validation_and_admission_precede_every_read_and_shared_faults_stop_the_walk() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    for ids in [
        vec![],
        vec![42, 42],
        vec![0],
        vec![i64::MAX],
        (1..=21).collect(),
    ] {
        assert!(matches!(
            client
                .discover_group_memberships(&ids, async || panic!("unexpected admission"))
                .await,
            Err(Error::InvalidInput(_))
        ));
    }
    script.expect(list(0).to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    let mut n = 0;
    let blocked = client
        .discover_group_memberships(&[42], || {
            n += 1;
            std::future::ready(if n == 1 {
                Ok(())
            } else {
                Err(Error::RateLimit {
                    retry_after_seconds: 17,
                    detail: String::new(),
                })
            })
        })
        .await;
    assert!(matches!(
        blocked,
        Err(Error::RateLimit {
            retry_after_seconds: 17,
            ..
        })
    ));
    script.expect(list(0).to_bytes(), Err(rpc(420, "FLOOD_WAIT")));
    assert!(matches!(
        client
            .discover_group_memberships(&[42], async || Ok(()))
            .await,
        Err(Error::RateLimit {
            retry_after_seconds: 12,
            ..
        })
    ));
    script.expect(
        list(0).to_bytes(),
        Ok(page(&[42, 43], vec![group(42).into(), group(43).into()])),
    );
    script.expect(get(42, 1042), Err(rpc(401, "SESSION_REVOKED")));
    assert!(matches!(
        client
            .discover_group_memberships(&[42, 43], async || Ok(()))
            .await,
        Err(Error::Auth(_))
    ));
    assert!(script.is_empty());
}

#[tokio::test]
async fn failed_archive_does_not_erase_a_verifiable_main_group() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    script.expect(list(0).to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    script.expect(list(1).to_bytes(), Err(rpc(500, "INTERNAL")));
    script.expect(get(42, 1042), Ok(response(group(42))));
    let rows = client
        .discover_group_memberships(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(
        rows.as_slice(),
        [Ok(Evidence::Member), Err(Error::TelegramApi(_))]
    ));
    assert!(script.is_empty());
}

#[tokio::test]
async fn discovery_stops_at_three_pages_per_folder_even_when_more_exist() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    for folder in [0, 1] {
        let mut request = list(folder);
        for cursor in [93, 92, 91] {
            let slice: Dialogs = tl::types::messages::DialogsSlice {
                count: 4000,
                dialogs: vec![group_dialog(cursor)],
                messages: vec![raw_tl_message(7, cursor as i32, cursor)],
                chats: vec![group(cursor).into()],
                users: vec![],
            }
            .into();
            script.expect(request.to_bytes(), Ok(slice.to_bytes()));
            request.exclude_pinned = true;
            request.offset_id = 7;
            request.offset_date = cursor as i32;
            request.offset_peer = tl::types::InputPeerChannel {
                channel_id: cursor,
                access_hash: cursor + 1000,
            }
            .into();
        }
    }
    let rows = client
        .discover_group_memberships(&[42], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(rows.as_slice(), [Ok(Evidence::UnresolvedPeer)]));
    assert!(script.is_empty());
}

#[tokio::test(start_paused = true)]
async fn discovery_timeout_yields_no_negative() {
    let (client, _runner, _root) = stalled_client().await;
    let rows = client
        .discover_group_memberships(&[42], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(rows.as_slice(), [Err(Error::Timeout { .. })]));
}

#[tokio::test]
async fn another_lookup_populating_the_cache_cannot_suppress_a_cold_recheck() {
    use grammers_session::types::{ChannelKind, PeerInfo};
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    script.expect(get(42, 0), Err(rpc(400, "CHANNEL_INVALID")));
    assert_eq!(client.probe_unmapped_supergroup(42).await.unwrap(), None);
    client
        .session
        .cache_peer(PeerInfo::Channel {
            id: 42,
            auth: Some(PeerAuth::from_hash(1042)),
            kind: Some(ChannelKind::Megagroup),
        })
        .await
        .unwrap();
    script.expect(list(0).to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    script.expect(get(42, 1042), Ok(response(group(42))));
    let rows = client
        .discover_group_memberships(&[42], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(rows.as_slice(), [Ok(Evidence::Member)]));
    script.expect(get(42, 1042), Err(rpc(400, "CHANNEL_PRIVATE")));
    assert_eq!(
        client.probe_unmapped_supergroup(42).await.unwrap(),
        Some(Evidence::AccessDenied)
    );
    assert!(script.is_empty());
}

#[test]
fn pinned_only_pages_advance_once_and_pagination_uses_the_correct_peer_and_timestamp() {
    let Dialog::Dialog(mut dialog) = group_dialog(42) else {
        unreachable!()
    };
    dialog.pinned = true;
    let mut page = tl::types::messages::DialogsSlice {
        count: 120,
        dialogs: vec![dialog.clone().into()],
        messages: vec![],
        users: vec![],
        chats: vec![],
    };
    let first = list(1);
    let mut seen = Vec::new();
    let unpinned = next_page(&first, &page, &mut seen).unwrap();
    assert!(unpinned.exclude_pinned);
    assert_eq!(unpinned.folder_id, Some(1));
    assert!(next_page(&unpinned, &page, &mut seen) == Err(FolderStop::CursorMissing));
    dialog.pinned = false;
    dialog.peer = tl::types::PeerUser { user_id: 42 }.into();
    page.dialogs = vec![dialog.clone().into()];
    let mut user = crate::test_helpers::raw_tl_user(42, None, None, None);
    user.access_hash = Some(82);
    page.users.push(user.into());
    page.messages.push(raw_tl_message(7, 500, 42));
    // Same numeric ID and message ID, wrong namespace. Cannot be the offset.
    assert!(next_page(&unpinned, &page, &mut seen) == Err(FolderStop::CursorMissing));
    let Message::Service(mut service) = raw_tl_message(7, 430, 42) else {
        unreachable!()
    };
    service.peer_id = dialog.peer;
    page.messages.push(service.into());
    let cursor = next_page(&unpinned, &page, &mut seen).unwrap();
    assert_eq!(cursor.offset_date, 430);
    assert_eq!(cursor.offset_id, 7);
    assert_eq!(
        cursor.offset_peer,
        InputPeer::User(tl::types::InputPeerUser {
            user_id: 42,
            access_hash: 82
        })
    );
    assert!(next_page(&cursor, &page, &mut seen) == Err(FolderStop::NoProgress));
}

fn after(folder: i32, id: i64) -> GetDialogs {
    GetDialogs {
        exclude_pinned: true,
        offset_id: 7,
        offset_date: 2_000_000_000 - id as i32,
        offset_peer: tl::types::InputPeerChannel {
            channel_id: id,
            access_hash: id + 1000,
        }
        .into(),
        ..list(folder)
    }
}

fn unrelated_page(start: i64) -> tl::types::messages::DialogsSlice {
    let mut slice = tl::types::messages::DialogsSlice {
        count: 600,
        dialogs: vec![],
        messages: vec![],
        chats: vec![],
        users: vec![],
    };
    for id in start..start + 100 {
        let mut channel = group(id);
        channel.megagroup = false;
        channel.broadcast = true;
        slice.dialogs.push(group_dialog(id));
        slice.chats.push(channel.into());
        slice
            .messages
            .push(raw_tl_message(7, 2_000_000_000 - id as i32, id));
    }
    slice
}

#[tokio::test]
async fn pagination_recovers_a_coherent_cursor_without_matching_by_title_or_crossing_peers() {
    for missing_date in [true, false] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let mut first = unrelated_page(1000);
        if missing_date {
            first.messages.pop();
            first.messages.push(raw_tl_message(7, 800, 9999));
            first.messages.push(raw_tl_message(8, 800, 1099));
        } else {
            let Chat::Channel(tail) = &mut first.chats[99] else {
                unreachable!()
            };
            tail.access_hash = None;
        }
        script.expect(list(0).to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
        script.expect(
            after(0, 1098).to_bytes(),
            Ok(page(&[42], vec![group(42).into()])),
        );
        script.expect(get(42, 1042), Ok(response(group(42))));
        let result = client
            .discover_group_memberships(&[42], async || Ok(()))
            .await
            .unwrap();
        assert!(matches!(result.as_slice(), [Ok(Evidence::Member)]));
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pagination_uses_spare_sibling_pages_in_either_direction_and_matches_group_listing() {
    use crate::telegram::client::metadata_fixture::MetadataFixture;
    for (folder, pages) in [(0, 4), (0, 5), (1, 4), (1, 5)] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let mut combined = Vec::new();
        let mut request = list(folder);
        for n in 1..=pages {
            if (n == 4 && folder == 0) || (n == 1 && folder == 1) {
                script.expect(list(1 - folder).to_bytes(), Ok(page(&[], vec![])));
            }
            if n == pages {
                let groups = vec![group(43).into(), group(42).into()];
                combined.extend(groups.clone());
                script.expect(request.to_bytes(), Ok(page(&[43, 42], groups)));
            } else {
                let start = 1000 + 100 * n;
                let p = unrelated_page(start);
                combined.extend(p.chats.clone());
                script.expect(request.to_bytes(), Ok(Dialogs::Slice(p).to_bytes()));
                request = after(folder, start + 99);
            }
        }
        for id in [42, 43] {
            script.expect(get(id, id + 1000), Ok(response(group(id))));
        }
        let mut calls = 0;
        let rows = client
            .discover_group_memberships(&[42, 43], || {
                calls += 1;
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(calls, pages + 3);
        assert!(matches!(
            rows.as_slice(),
            [Ok(Evidence::Member), Ok(Evidence::Member)]
        ));
        assert!(script.is_empty());
        assert!(
            client
                .session
                .peer_ref(PeerId::channel(1100).unwrap())
                .await
                .unwrap()
                .is_none()
        );
        client.set_metadata_fixture(MetadataFixture {
            dialogs: combined,
            ..Default::default()
        });
        let listed = client
            .get_joined_groups(100, 0, async || Ok(()))
            .await
            .unwrap();
        assert_eq!(
            listed
                .channels
                .iter()
                .map(|c| c.id.get())
                .collect::<Vec<_>>(),
            [43, 42]
        );
    }
}

#[tokio::test]
async fn pagination_folder_local_offset_rejection_does_not_hide_archived_members() {
    for name in ["PEER_ID_INVALID", "OFFSET_PEER_ID_INVALID"] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        script.expect(
            list(0).to_bytes(),
            Ok(Dialogs::Slice(unrelated_page(1000)).to_bytes()),
        );
        script.expect(after(0, 1099).to_bytes(), Err(rpc(400, name)));
        script.expect(list(1).to_bytes(), Ok(page(&[42], vec![group(42).into()])));
        script.expect(get(42, 1042), Ok(response(group(42))));
        let rows = client
            .discover_group_memberships(&[42, 43], async || Ok(()))
            .await
            .unwrap();
        assert!(matches!(rows[0], Ok(Evidence::Member)));
        assert!(!matches!(
            rows[1],
            Ok(Evidence::NotMember | Evidence::Member)
        ));
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pagination_overlap_is_safe_only_for_consistent_full_references() {
    for conflict in [false, true] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let first = tl::types::messages::DialogsSlice {
            count: 3,
            dialogs: vec![group_dialog(90), group_dialog(42)],
            messages: vec![raw_tl_message(7, 2_000_000_000 - 90, 90)],
            chats: vec![group(90).into(), group(42).into()],
            users: vec![],
        };
        script.expect(list(0).to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
        let mut repeated = group(42);
        repeated.left = conflict;
        script.expect(
            after(0, 90).to_bytes(),
            Ok(page(&[42, 43], vec![repeated.into(), group(43).into()])),
        );
        if !conflict {
            script.expect(get(42, 1042), Ok(response(group(42))));
        }
        script.expect(get(43, 1043), Ok(response(group(43))));
        let results = client
            .discover_group_memberships(&[42, 43], async || Ok(()))
            .await
            .unwrap();
        assert_eq!(
            results[0].as_ref().unwrap(),
            &if conflict {
                Evidence::Inconclusive
            } else {
                Evidence::Member
            }
        );
        assert!(matches!(results[1], Ok(Evidence::Member)));
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pagination_repeated_cursor_stops_without_mixing_coordinates_or_looping() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    for (request, start) in [
        (list(0), 1000),
        (after(0, 1099), 1100),
        (after(0, 1199), 1000),
    ] {
        script.expect(
            request.to_bytes(),
            Ok(Dialogs::Slice(unrelated_page(start)).to_bytes()),
        );
    }
    script.expect(list(1).to_bytes(), Ok(page(&[], vec![])));
    let rows = client
        .discover_group_memberships(&[42], async || Ok(()))
        .await
        .unwrap();
    assert!(matches!(rows.as_slice(), [Ok(Evidence::UnresolvedPeer)]));
    assert!(script.is_empty());
}

#[tokio::test]
async fn pagination_trace_distinguishes_unseen_hash_rejection_and_final_read() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut no_hash = group(42);
    no_hash.access_hash = Some(0);
    let mut incomplete = group(43);
    incomplete.min = true;
    script.expect(
        list(0).to_bytes(),
        Ok(page(
            &[42, 43, 44],
            vec![no_hash.into(), incomplete.into(), group(44).into()],
        )),
    );
    let mut archive = unrelated_page(1200);
    archive.messages.clear();
    script.expect(list(1).to_bytes(), Ok(Dialogs::Slice(archive).to_bytes()));
    script.expect(get(44, 1044), Err(rpc(400, "CHANNEL_INVALID")));
    let (rows, trace) = client
        .discover_group_memberships_traced(&[44, 42, 43, 45], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(trace.main, FolderStop::Terminal);
    assert_eq!(trace.archive, FolderStop::CursorMissing);
    assert_eq!(
        trace.rows,
        [
            DiscoveryStage::Recheck,
            DiscoveryStage::MissingHash,
            DiscoveryStage::RejectedPeer,
            DiscoveryStage::NotSeen
        ]
    );
    assert!(
        rows.iter()
            .all(|r| matches!(r, Ok(Evidence::UnresolvedPeer | Evidence::Inconclusive)))
    );
    assert!(script.is_empty());
}

#[tokio::test]
async fn pagination_six_page_limit_does_not_guess_or_read_a_seventh_page() {
    for main in [1, 2, 3, 4, 5] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let mut requests = [list(0), list(1)];
        let mut calls = [0, 0];
        let schedule = match main {
            1 => [0, 1, 1, 1, 1, 1],
            2 => [0, 0, 1, 1, 1, 1],
            3 => [0, 0, 0, 1, 1, 1],
            4 => [0, 0, 0, 1, 1, 0],
            5 => [0, 0, 0, 1, 0, 0],
            _ => unreachable!(),
        };
        for folder in schedule {
            let count = if folder == 0 { main } else { 6 - main };
            let start = 1000 + folder as i64 * 1000 + calls[folder] * 100;
            calls[folder] += 1;
            let payload = if count < 3 && calls[folder] == count {
                page(&[], vec![])
            } else {
                Dialogs::Slice(unrelated_page(start)).to_bytes()
            };
            script.expect(requests[folder].to_bytes(), Ok(payload));
            requests[folder] = after(folder as i32, start + 99);
        }
        let mut admissions = 0;
        let (rows, trace) = client
            .discover_group_memberships_traced(&[42], || {
                admissions += 1;
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        assert_eq!(calls, [main, 6 - main]);
        assert_eq!(admissions, 6);
        assert_eq!(
            trace.main,
            if main < 3 {
                FolderStop::Terminal
            } else {
                FolderStop::PageBudget
            }
        );
        assert_eq!(
            trace.archive,
            if main > 3 {
                FolderStop::Terminal
            } else {
                FolderStop::PageBudget
            }
        );
        assert_eq!(trace.rows, [DiscoveryStage::NotSeen]);
        assert!(matches!(rows.as_slice(), [Ok(Evidence::UnresolvedPeer)]));
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pagination_scope_and_flood_faults_never_spill_into_the_archive() {
    for (code, name) in [
        (420, "FLOOD_WAIT"),
        (401, "SESSION_REVOKED"),
        (500, "PEER_ID_INVALID"),
    ] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        script.expect(
            list(0).to_bytes(),
            Ok(Dialogs::Slice(unrelated_page(1000)).to_bytes()),
        );
        script.expect(after(0, 1099).to_bytes(), Err(rpc(code, name)));
        let result = client
            .discover_group_memberships_traced(&[42], async || Ok(()))
            .await;
        match code {
            420 => assert!(matches!(
                result,
                Err(Error::RateLimit {
                    retry_after_seconds: 12,
                    ..
                })
            )),
            401 => assert!(matches!(result, Err(Error::Auth(_)))),
            _ => {
                let (rows, trace) = result.unwrap();
                assert_eq!(trace.main, FolderStop::Failed);
                assert_eq!(trace.archive, FolderStop::NotStarted);
                assert!(matches!(rows.as_slice(), [Err(Error::TelegramApi(_))]));
            }
        }
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pagination_never_reports_unused_capacity_as_a_budget_stop_after_a_shared_failure() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut request = list(0);
    for start in [1000, 1100, 1200] {
        script.expect(
            request.to_bytes(),
            Ok(Dialogs::Slice(unrelated_page(start)).to_bytes()),
        );
        request = after(0, start + 99);
    }
    script.expect(list(1).to_bytes(), Err(rpc(500, "INTERNAL")));
    let (rows, trace) = client
        .discover_group_memberships_traced(&[42], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(trace.main, FolderStop::Failed);
    assert_eq!(trace.archive, FolderStop::Failed);
    assert!(matches!(rows.as_slice(), [Err(Error::TelegramApi(_))]));
}

#[test]
fn pagination_avoids_ambiguous_cursor_values() {
    for ambiguous_date in [false, true] {
        let mut p = unrelated_page(1000);
        if ambiguous_date {
            p.messages.push(raw_tl_message(7, 200, 1099));
        } else {
            let mut other = group(1099);
            other.access_hash = Some(91);
            p.chats.push(other.into());
        }
        assert_eq!(next_page(&list(0), &p, &mut vec![]), Ok(after(0, 1098)));
    }
}

fn sdk_first() -> GetDialogs {
    GetDialogs {
        folder_id: None,
        ..list(0)
    }
}
fn sdk_after(id: i64) -> GetDialogs {
    GetDialogs {
        folder_id: None,
        ..after(0, id)
    }
}

#[tokio::test]
async fn ordinary_sdk_generated_offsets_are_identical_for_directory_and_membership() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    for projection in [true, false] {
        let mut request = GetDialogs {
            folder_id: None,
            ..list(0)
        };
        for n in 0..7 {
            let start = 1000 + 100 * n;
            let mut slice = unrelated_page(start);
            slice.count = 702;
            script.expect(request.to_bytes(), Ok(Dialogs::Slice(slice).to_bytes()));
            request = GetDialogs {
                folder_id: None,
                ..after(0, start + 99)
            };
        }
        let Dialog::Dialog(mut archived) = group_dialog(43) else {
            unreachable!()
        };
        archived.folder_id = Some(1);
        let final_page = Dialogs::Dialogs(tl::types::messages::Dialogs {
            dialogs: vec![group_dialog(42), archived.into()],
            chats: vec![group(42).into(), group(43).into()],
            messages: vec![],
            users: vec![],
        });
        script.expect(request.to_bytes(), Ok(final_page.to_bytes()));
        if projection {
            let mut calls = 0;
            let rows = client
                .joined_group_memberships(&[42, 43, 44], || {
                    calls += 1;
                    std::future::ready(Ok(()))
                })
                .await
                .unwrap();
            assert_eq!(
                rows,
                [Evidence::Member, Evidence::Member, Evidence::NotMember]
            );
            assert_eq!(calls, 8);
        } else {
            let groups = client
                .get_joined_groups(100, 0, async || Ok(()))
                .await
                .unwrap();
            assert_eq!(groups.total, 2);
            assert_eq!(
                groups
                    .channels
                    .iter()
                    .map(|g| g.id.get())
                    .collect::<Vec<_>>(),
                [42, 43]
            );
        }
        assert!(script.is_empty());
        assert!(
            client
                .session
                .peer(PeerId::channel(1000).unwrap())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            client
                .session
                .updates_state()
                .await
                .unwrap()
                .channels
                .is_empty()
        );
    }
}

#[tokio::test]
async fn joined_list_basic_user_and_old_migrated_chats_never_prove_supergroup_membership() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let Dialog::Dialog(mut basic) = group_dialog(42) else {
        unreachable!()
    };
    basic.peer = tl::types::PeerChat { chat_id: 42 }.into();
    let mut user = basic.clone();
    user.peer = tl::types::PeerUser { user_id: 43 }.into();
    let old = tl::types::Chat {
        creator: false,
        left: false,
        deactivated: true,
        call_active: false,
        call_not_empty: false,
        noforwards: false,
        id: 42,
        title: "Old".into(),
        photo: tl::enums::ChatPhoto::Empty,
        participants_count: 1,
        date: 0,
        version: 1,
        migrated_to: Some(
            tl::types::InputChannel {
                channel_id: 44,
                access_hash: 70,
            }
            .into(),
        ),
        admin_rights: None,
        default_banned_rights: None,
    };
    let reply: Dialogs = tl::types::messages::Dialogs {
        dialogs: vec![basic.into(), user.into()],
        chats: vec![old.into(), group(45).into()],
        users: vec![crate::test_helpers::raw_tl_user(43, None, None, None).into()],
        messages: vec![],
    }
    .into();
    script.expect(sdk_first().to_bytes(), Ok(reply.to_bytes()));

    let rows = client
        .joined_group_memberships(&[42, 43, 44, 45], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            Evidence::NotMember,
            Evidence::NotMember,
            Evidence::Inconclusive,
            Evidence::Inconclusive
        ]
    );
    assert!(script.is_empty());
}

#[tokio::test(start_paused = true)]
async fn joined_list_deadline_cannot_certify_absence() {
    let (client, _runner, _root) = stalled_client().await;
    let mut count = 0;
    let rows = client
        .joined_group_memberships(&[42], || {
            count += 1;
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    assert_eq!(rows, [Evidence::Inconclusive]);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn sdk_partial_error_preserves_positives_but_flood_and_owner_failure_abort() {
    use super::super::ListStop;
    for (code, name) in [
        (500, "INTERNAL"),
        (400, "OFFSET_PEER_ID_INVALID"),
        (420, "FLOOD_WAIT"),
        (401, "SESSION_REVOKED"),
    ] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let mut first = unrelated_page(1000);
        first.dialogs[0] = group_dialog(42);
        first.chats[0] = group(42).into();
        script.expect(sdk_first().to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
        script.expect(sdk_after(1099).to_bytes(), Err(rpc(code, name)));
        let result = client
            .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
            .await;
        match code {
            420 => assert!(matches!(
                result,
                Err(Error::RateLimit {
                    retry_after_seconds: 12,
                    ..
                })
            )),
            401 => assert!(matches!(result, Err(Error::Auth(_)))),
            _ => {
                let (rows, coverage) = result.unwrap();
                assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
                assert!(coverage.paginated && !coverage.complete);
                assert_eq!(coverage.stop, ListStop::Upstream);
            }
        }
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn sdk_list_ambiguous_or_minimal_or_inaccessible_peers_are_not_confirmed() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut min = group(42);
    min.min = true;
    let mut broadcast = group(43);
    broadcast.broadcast = true;
    broadcast.megagroup = false;
    let denied = tl::types::ChannelForbidden {
        id: 45,
        access_hash: 3,
        title: "Private".into(),
        broadcast: false,
        megagroup: true,
        monoforum: false,
        until_date: None,
    };
    let mut no_hash = group(47);
    no_hash.access_hash = None;
    let mut channel = group(48);
    channel.monoforum = true;
    script.expect(
        sdk_first().to_bytes(),
        Ok(page(
            &[42, 43, 44, 45, 46, 47, 48],
            vec![
                min.into(),
                broadcast.into(),
                denied.into(),
                group(46).into(),
                group(46).into(),
                no_hash.into(),
                channel.into(),
            ],
        )),
    );
    let (rows, trace) = client
        .joined_group_memberships_with_coverage(&[42, 43, 44, 45, 46, 47, 48], async || Ok(()))
        .await
        .unwrap();
    assert!(!trace.complete);
    assert_eq!(rows[5], Evidence::Member);
    assert!(
        rows.iter()
            .enumerate()
            .all(|(i, r)| i == 5 || *r == Evidence::Inconclusive)
    );
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_list_validation_and_cancellation_stop_before_network() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    for ids in [vec![42, 42], vec![], vec![0], (1..=21).collect()] {
        assert!(matches!(
            client
                .joined_group_memberships(&ids, async || panic!("invalid admission"))
                .await,
            Err(Error::InvalidInput(_))
        ));
    }
    script.expect(
        sdk_first().to_bytes(),
        Ok(Dialogs::Slice(unrelated_page(1000)).to_bytes()),
    );
    let mut admitted = false;
    let result = client
        .joined_group_memberships(&[42, 43], || {
            std::future::ready(if std::mem::replace(&mut admitted, true) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            })
        })
        .await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_list_keeps_ambiguous_and_empty_segments_unknown() {
    for case in [
        "empty_slice",
        "not_modified",
        "repeat",
        "short",
        "missing_hash",
        "count_mismatch",
        "no_offset",
    ] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let mut first = unrelated_page(1000);
        first.dialogs[0] = group_dialog(42);
        first.chats[0] = group(42).into();
        first.count = 102;
        let mut matched = true;
        match case {
            "empty_slice" => {
                matched = false;
                first.dialogs.clear();
                first.chats.clear();
                first.messages.clear();
                first.count = 0;
            }
            "short" => {
                first.dialogs.truncate(1);
            }
            "missing_hash" => {
                let Chat::Channel(last) = &mut first.chats[99] else {
                    unreachable!()
                };
                last.access_hash = None;
            }
            "no_offset" => {
                first.messages.clear();
            }
            _ => (),
        }
        let data = Dialogs::Slice(first).to_bytes();
        script.expect(sdk_first().to_bytes(), Ok(data.clone()));
        match case {
            "repeat" => script.expect(sdk_after(1099).to_bytes(), Ok(data)),
            "not_modified" => script.expect(
                sdk_after(1099).to_bytes(),
                Ok(
                    Dialogs::NotModified(tl::types::messages::DialogsNotModified { count: 102 })
                        .to_bytes(),
                ),
            ),
            "count_mismatch" => script.expect(sdk_after(1099).to_bytes(), Ok(page(&[], vec![]))),
            _ => (),
        }
        let (rows, trace) = client
            .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
            .await
            .unwrap();
        assert!(!trace.complete, "{case}");
        assert_eq!(
            rows,
            [
                if matched {
                    Evidence::Member
                } else {
                    Evidence::Inconclusive
                },
                Evidence::Inconclusive
            ],
            "{case}"
        );
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn sdk_list_pins_and_archive_prove_positives_hashless_or_left_even_with_top_messages() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let Dialog::Dialog(mut pin) = group_dialog(42) else {
        unreachable!()
    };
    pin.pinned = true;
    pin.folder_id = Some(1);
    let mut no_hash = group(42);
    no_hash.access_hash = None;
    let mut left = group(43);
    left.left = true;
    let d = tl::types::messages::Dialogs {
        dialogs: vec![pin.into(), group_dialog(43)],
        chats: vec![no_hash.into(), left.into()],
        users: vec![],
        messages: vec![raw_tl_message(7, 234, 42)],
    };
    script.expect(sdk_first().to_bytes(), Ok(Dialogs::Dialogs(d).to_bytes()));
    let (rows, trace) = client
        .joined_group_memberships_with_coverage(&[42, 43, 44], async || Ok(()))
        .await
        .unwrap();
    assert!(trace.complete && !trace.paginated);
    assert_eq!(
        rows,
        [Evidence::Member, Evidence::NotMember, Evidence::NotMember]
    );
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_bridge_rejects_non_dialog_requests_without_forwarding() {
    let (handle, mut receiver) = grammers_mtsender::SenderPoolHandle::dialog_requests();
    let (sent, received) =
        tokio::join!(handle.raw_invoke_in_dc(1, get(42, 0)), receiver.next_page());
    assert!(sent.is_err() && received.is_err());
}

#[tokio::test]
async fn sdk_does_not_lose_the_next_page_when_an_archive_summary_is_in_the_first_slice() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    first.dialogs[0] = archive_summary(1000);
    script.expect(sdk_first().to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
    script.expect(
        sdk_after(1099).to_bytes(),
        Ok(page(&[43], vec![group(43).into()])),
    );
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(rows, [Evidence::Inconclusive, Evidence::Member]);
    assert!(coverage.paginated && !coverage.complete);
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_controls_cursor_and_can_continue_past_missing_tail_message() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    first.messages.pop();
    script.expect(sdk_first().to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
    // This is the actual pinned SDK request, not an offset built by Connector.
    let mut next = sdk_after(1099);
    next.offset_date += 1;
    script.expect(next.to_bytes(), Ok(page(&[43], vec![group(43).into()])));
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(rows, [Evidence::Inconclusive, Evidence::Member]);
    assert!(!coverage.complete && coverage.paginated);
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_unambiguous_archive_summary_with_a_real_dialog_keeps_the_directory_usable() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let summary = archive_summary(42);
    let Dialog::Dialog(mut archived) = group_dialog(42) else {
        unreachable!()
    };
    archived.folder_id = Some(1);
    let response = Dialogs::Dialogs(tl::types::messages::Dialogs {
        dialogs: vec![summary, group_dialog(43), archived.into()],
        chats: vec![group(43).into(), group(42).into()],
        messages: vec![],
        users: vec![],
    })
    .to_bytes();
    script.expect(sdk_first().to_bytes(), Ok(response.clone()));
    let directory = client
        .get_joined_groups(100, 0, async || Ok(()))
        .await
        .unwrap();
    assert_eq!(
        directory
            .channels
            .iter()
            .map(|c| c.id.get())
            .collect::<Vec<_>>(),
        [43, 42]
    );
    script.expect(sdk_first().to_bytes(), Ok(response));
    let result = client
        .joined_group_memberships(&[42, 43, 44], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(
        result,
        [Evidence::Member, Evidence::Member, Evidence::NotMember]
    );
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_ambiguous_tail_cannot_certify_coverage_even_if_count_matches() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    first.messages.insert(0, raw_tl_message(9, 800, 1099));
    script.expect(sdk_first().to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
    let next = GetDialogs {
        offset_date: 800,
        offset_id: 9,
        ..sdk_after(1099)
    };
    script.expect(next.to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert!(coverage.paginated && !coverage.complete);
    assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_unrelated_community_never_blocks_real_groups_or_acts_as_a_group() {
    for collapsed in [false, true] {
        let (mut client, _runner, _root) = stalled_client().await;
        client.send_adapter.fixture = Some(Default::default());
        let script = client.send_adapter.fixture.as_ref().unwrap();
        let Dialog::Dialog(row) = group_dialog(90) else {
            unreachable!()
        };
        let community = tl::types::Community {
            creator: false,
            left: false,
            min: false,
            collapsed_in_dialogs: collapsed,
            id: 90,
            access_hash: Some(1090),
            title: "Other".into(),
            photo: tl::enums::ChatPhoto::Empty,
            date: 0,
            admin_rights: None,
            default_banned_rights: None,
        };
        let community_dialog = tl::types::DialogCommunity {
            pinned: false,
            community_id: 90,
            notify_settings: row.notify_settings,
        };
        let response = Dialogs::Dialogs(tl::types::messages::Dialogs {
            dialogs: vec![community_dialog.into(), group_dialog(42)],
            chats: vec![community.into(), group(42).into()],
            messages: vec![],
            users: vec![],
        })
        .to_bytes();
        script.expect(sdk_first().to_bytes(), Ok(response.clone()));
        let directory = client
            .get_joined_groups(100, 0, async || Ok(()))
            .await
            .unwrap();
        assert_eq!(directory.total, 1);
        assert_eq!(directory.channels[0].id.get(), 42);
        script.expect(sdk_first().to_bytes(), Ok(response));
        let (rows, trace) = client
            .joined_group_memberships_with_coverage(&[42, 43, 90], async || Ok(()))
            .await
            .unwrap();
        assert_eq!(rows[0], Evidence::Member);
        assert_eq!(rows[2], Evidence::Inconclusive);
        assert_eq!(
            rows[1],
            if collapsed {
                Evidence::Inconclusive
            } else {
                Evidence::NotMember
            }
        );
        assert_eq!(trace.complete, !collapsed);
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn sdk_archive_preview_alone_preserves_directory_groups_but_cannot_establish_absence() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    first.dialogs[0] = archive_summary(1000);
    for _ in 0..2 {
        script.expect(
            sdk_first().to_bytes(),
            Ok(Dialogs::Slice(first.clone()).to_bytes()),
        );
        script.expect(
            sdk_after(1099).to_bytes(),
            Ok(page(&[42], vec![group(42).into()])),
        );
    }
    let directory = client
        .get_joined_groups(100, 0, async || Ok(()))
        .await
        .unwrap();
    assert_eq!(directory.total, 1);
    assert_eq!(directory.channels[0].id.get(), 42);
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
    assert!(coverage.paginated && !coverage.complete);
    assert!(script.is_empty());
}

#[tokio::test]
async fn sdk_community_at_a_page_boundary_does_not_hide_the_next_group() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    let Dialog::Dialog(d) = group_dialog(1099) else {
        unreachable!()
    };
    first.dialogs[99] = tl::types::DialogCommunity {
        pinned: false,
        community_id: 1099,
        notify_settings: d.notify_settings,
    }
    .into();
    first.chats[99] = tl::types::Community {
        creator: false,
        left: false,
        min: false,
        collapsed_in_dialogs: false,
        id: 1099,
        access_hash: Some(2099),
        title: "Other".into(),
        photo: tl::enums::ChatPhoto::Empty,
        date: 0,
        admin_rights: None,
        default_banned_rights: None,
    }
    .into();
    first.messages.pop();
    let mut sdk_offset = sdk_after(1099);
    sdk_offset.offset_date += 1;
    for _ in 0..2 {
        script.expect(
            sdk_first().to_bytes(),
            Ok(Dialogs::Slice(first.clone()).to_bytes()),
        );
        script.expect(
            sdk_offset.to_bytes(),
            Ok(page(&[42], vec![group(42).into()])),
        );
    }
    let groups = client
        .get_joined_groups(100, 0, async || Ok(()))
        .await
        .unwrap();
    assert_eq!(groups.total, 1);
    let (rows, c) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert!(c.paginated && !c.complete);
    assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
    assert!(script.is_empty());
}

fn archive_summary(id: i64) -> Dialog {
    tl::types::DialogFolder {
        pinned: true,
        folder: tl::types::Folder {
            autofill_new_broadcasts: false,
            autofill_public_groups: false,
            autofill_new_correspondents: false,
            id: 1,
            title: String::new(),
            photo: None,
        }
        .into(),
        peer: tl::types::PeerChannel { channel_id: id }.into(),
        top_message: 7,
        unread_muted_peers_count: 0,
        unread_unmuted_peers_count: 0,
        unread_muted_messages_count: 0,
        unread_unmuted_messages_count: 0,
    }
    .into()
}

#[tokio::test]
async fn sdk_pinned_summary_can_be_excluded_from_later_slice_total() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 101;
    first.dialogs[0] = archive_summary(1000);
    let terminal = tl::types::messages::DialogsSlice {
        count: 100,
        dialogs: vec![group_dialog(42)],
        chats: vec![group(42).into()],
        messages: vec![],
        users: vec![],
    };
    for _ in 0..2 {
        script.expect(
            sdk_first().to_bytes(),
            Ok(Dialogs::Slice(first.clone()).to_bytes()),
        );
        script.expect(
            sdk_after(1099).to_bytes(),
            Ok(Dialogs::Slice(terminal.clone()).to_bytes()),
        );
    }
    let directory = client
        .get_joined_groups(20, 0, async || Ok(()))
        .await
        .unwrap();
    assert_eq!(directory.total, 1);
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
    assert!(!coverage.complete);
}

#[tokio::test]
async fn sdk_preview_and_tail_sharing_a_message_cannot_prove_absence() {
    let (mut client, _runner, _root) = stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let mut first = unrelated_page(1000);
    first.count = 100;
    first.dialogs[0] = archive_summary(1099);
    let Dialog::Dialog(archived) = &mut first.dialogs[99] else {
        unreachable!()
    };
    archived.folder_id = Some(1);
    script.expect(sdk_first().to_bytes(), Ok(Dialogs::Slice(first).to_bytes()));
    let mut actual = sdk_after(1099);
    actual.offset_date += 1;
    script.expect(actual.to_bytes(), Ok(page(&[42], vec![group(42).into()])));
    let (rows, coverage) = client
        .joined_group_memberships_with_coverage(&[42, 43], async || Ok(()))
        .await
        .unwrap();
    assert!(coverage.paginated && !coverage.complete);
    assert_eq!(rows, [Evidence::Member, Evidence::Inconclusive]);
    assert!(script.is_empty());
}
