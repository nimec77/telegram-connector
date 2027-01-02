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
    let unpinned = next_page(&first, &page).unwrap();
    assert!(unpinned.exclude_pinned);
    assert_eq!(unpinned.folder_id, Some(1));
    assert!(next_page(&unpinned, &page).is_none());
    dialog.pinned = false;
    dialog.peer = tl::types::PeerUser { user_id: 42 }.into();
    page.dialogs = vec![dialog.clone().into()];
    let mut user = crate::test_helpers::raw_tl_user(42, None, None, None);
    user.access_hash = Some(82);
    page.users.push(user.into());
    page.messages.push(raw_tl_message(7, 500, 42));
    // Same numeric ID and message ID, wrong namespace. Cannot be the offset.
    assert!(next_page(&unpinned, &page).is_none());
    let Message::Service(mut service) = raw_tl_message(7, 430, 42) else {
        unreachable!()
    };
    service.peer_id = dialog.peer;
    page.messages.push(service.into());
    let cursor = next_page(&unpinned, &page).unwrap();
    assert_eq!(cursor.offset_date, 430);
    assert_eq!(cursor.offset_id, 7);
    assert_eq!(
        cursor.offset_peer,
        InputPeer::User(tl::types::InputPeerUser {
            user_id: 42,
            access_hash: 82
        })
    );
    assert!(next_page(&cursor, &page).is_none());
}
