use super::*;
use crate::test_helpers::raw_tl_channel;
use MembershipEvidence as Evidence;
use grammers_mtsender::RpcError;

fn channel() -> tl::types::Channel {
    let mut row = raw_tl_channel(42, "Synthetic", Some("fixture_alias"));
    row.megagroup = true;
    row.broadcast = false;
    row.access_hash = Some(71);
    row
}

fn resolve(peer: tl::enums::Peer, chats: Vec<tl::enums::Chat>) -> Result<PeerRef, Evidence> {
    verified_reference(
        PeerId::channel(42).unwrap(),
        "Fixture_Alias",
        &tl::types::contacts::ResolvedPeer {
            peer,
            chats,
            users: vec![],
        }
        .into(),
    )
    .map(|(peer, _)| peer)
}

#[test]
fn public_locator_requires_one_matching_typed_full_group_and_usable_reference() {
    let peer = || tl::types::PeerChannel { channel_id: 42 }.into();
    let r = channel();
    let target = resolve(peer(), vec![r.clone().into()]).unwrap();
    assert_eq!(target.id, PeerId::channel(42).unwrap());
    assert_eq!(target.auth.hash(), 71);
    for wrong in [
        tl::types::PeerUser { user_id: 42 }.into(),
        tl::types::PeerChat { chat_id: 42 }.into(),
        tl::types::PeerChannel { channel_id: 43 }.into(),
    ] {
        assert_eq!(
            resolve(wrong, vec![r.clone().into()]),
            Err(Evidence::TargetMismatch)
        );
    }
    for row in [
        tl::types::Channel {
            id: 43,
            ..r.clone()
        },
        tl::types::Channel {
            min: true,
            ..r.clone()
        },
        tl::types::Channel {
            broadcast: true,
            ..r.clone()
        },
        tl::types::Channel {
            monoforum: true,
            ..r.clone()
        },
        tl::types::Channel {
            megagroup: false,
            ..r.clone()
        },
        tl::types::Channel {
            username: Some("renamed".into()),
            ..r.clone()
        },
        tl::types::Channel {
            access_hash: None,
            ..r.clone()
        },
        tl::types::Channel {
            access_hash: Some(0),
            ..r.clone()
        },
    ] {
        assert!(resolve(peer(), vec![row.into()]).is_err());
    }
    assert!(resolve(peer(), vec![]).is_err());
    assert!(resolve(peer(), vec![r.clone().into(), r.into()]).is_err());
}

#[test]
fn membership_rechecks_the_pinned_peer_and_does_not_trust_the_resolver_as_proof() {
    let r = channel();
    let peer = PeerRef {
        id: PeerId::channel(42).unwrap(),
        auth: PeerAuth::from_hash(71),
    };
    let check = |rows| {
        observe(
            peer,
            Some("fixture_alias"),
            tl::types::messages::Chats { chats: rows }.into(),
        )
    };
    assert_eq!(check(vec![r.clone().into()]), Evidence::Member);
    let left = tl::types::Channel {
        left: true,
        ..r.clone()
    };
    assert_eq!(check(vec![left.clone().into()]), Evidence::NotMember);
    assert_eq!(
        check(vec![left.into(), r.clone().into()]),
        Evidence::Inconclusive
    );
    assert_eq!(
        check(vec![
            tl::types::Channel {
                min: true,
                ..r.clone()
            }
            .into()
        ]),
        Evidence::Inconclusive
    );
    assert_eq!(
        check(vec![
            tl::types::Channel {
                access_hash: Some(72),
                ..r.clone()
            }
            .into()
        ]),
        Evidence::Inconclusive
    );
    assert_eq!(
        check(vec![
            tl::types::Channel {
                username: Some("new_name".into()),
                ..r.clone()
            }
            .into()
        ]),
        Evidence::TargetMismatch
    );
    assert_eq!(
        check(vec![
            tl::types::Channel {
                id: 43,
                ..r.clone()
            }
            .into()
        ]),
        Evidence::TargetMismatch
    );
    assert_eq!(
        check(vec![
            tl::types::ChannelForbidden {
                broadcast: false,
                megagroup: true,
                monoforum: false,
                id: 42,
                access_hash: 71,
                title: "hidden".into(),
                until_date: None
            }
            .into()
        ]),
        Evidence::AccessDenied
    );
    assert_eq!(
        observe(
            peer,
            None,
            tl::types::messages::ChatsSlice {
                count: 2,
                chats: vec![r.into()]
            }
            .into()
        ),
        Evidence::Inconclusive
    );
}

#[test]
fn forbidden_or_unknown_rpc_responses_are_never_assumed_to_be_nonmembership() {
    let failure = |code, name: &str, known| {
        classify(
            InvocationError::Rpc(RpcError {
                code,
                name: name.to_owned(),
                value: Some(90),
                caused_by: None,
            }),
            known,
        )
    };
    for known in [false, true] {
        assert_eq!(
            failure(406, "CHANNEL_PRIVATE", known).unwrap(),
            Evidence::AccessDenied
        );
        assert_eq!(
            failure(400, "CHANNEL_INVALID", known).unwrap(),
            Evidence::UnresolvedPeer
        );
        assert_eq!(
            failure(400, "PEER_ID_INVALID", known).unwrap(),
            Evidence::UnresolvedPeer
        );
    }
    assert_eq!(
        failure(400, "USER_NOT_PARTICIPANT", true).unwrap(),
        Evidence::NotMember
    );
    assert_eq!(
        failure(400, "USER_NOT_PARTICIPANT", false).unwrap(),
        Evidence::UnresolvedPeer
    );
    assert!(matches!(
        failure(420, "FLOOD_WAIT", true),
        Err(Error::RateLimit {
            retry_after_seconds: 90,
            ..
        })
    ));
    assert!(matches!(
        failure(401, "SESSION_REVOKED", true),
        Err(Error::Auth(_))
    ));
    assert!(matches!(
        failure(500, "INTERNAL", false),
        Err(Error::TelegramApi(_))
    ));
}

#[test]
fn unexpected_error_code_cannot_confirm_a_negative() {
    let err = InvocationError::Rpc(RpcError {
        code: 500,
        name: "USER_NOT_PARTICIPANT".into(),
        value: None,
        caused_by: None,
    });
    assert!(classify(err, true).is_err());
}

#[test]
fn invalid_provider_id_never_reaches_peer_conversion() {
    let peer = tl::types::PeerChannel {
        channel_id: i64::MAX,
    }
    .into();
    assert_eq!(
        resolve(peer, vec![channel().into()]),
        Err(Evidence::TargetMismatch)
    );
}

#[tokio::test]
async fn group_membership_check_uses_only_the_same_session_and_exact_resolved_peer() {
    use grammers_session::types::{ChannelKind, PeerInfo};
    use tl::Serializable as _;
    let (mut client, _runner, _root) =
        crate::telegram::client::client_fixture::stalled_client().await;
    client.send_adapter.fixture = Some(Default::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let get = |hash| {
        tl::functions::channels::GetChannels {
            id: vec![
                tl::types::InputChannel {
                    channel_id: 42,
                    access_hash: hash,
                }
                .into(),
            ],
        }
        .to_bytes()
    };
    let absent = || {
        Err(InvocationError::Rpc(RpcError {
            code: 400,
            name: "USER_NOT_PARTICIPANT".into(),
            value: None,
            caused_by: None,
        }))
    };
    let name = Username::new("fixture_alias").unwrap();
    let read = async |alias: Option<&Username>| {
        client
            .supergroup_membership_evidence(42, alias, async || Ok(()))
            .await
            .unwrap()
    };
    script.expect(
        get(0),
        Err(InvocationError::Rpc(RpcError {
            code: 400,
            name: "CHANNEL_INVALID".into(),
            value: None,
            caused_by: None,
        })),
    );
    assert_eq!(read(None).await, Evidence::UnresolvedPeer);
    script.expect(get(0), absent());
    assert_eq!(read(None).await, Evidence::UnresolvedPeer);
    client
        .session
        .cache_peer(PeerInfo::Channel {
            id: 42,
            auth: Some(PeerAuth::from_hash(37)),
            kind: Some(ChannelKind::Broadcast),
        })
        .await
        .unwrap();
    script.expect(get(37), absent());
    assert_eq!(read(None).await, Evidence::UnresolvedPeer);
    let resolve = tl::functions::contacts::ResolveUsername {
        username: name.as_str().to_owned(),
        referer: None,
    }
    .to_bytes();
    let data: tl::enums::contacts::ResolvedPeer = tl::types::contacts::ResolvedPeer {
        peer: tl::types::PeerChannel { channel_id: 42 }.into(),
        chats: vec![channel().into()],
        users: vec![],
    }
    .into();
    let response: tl::enums::messages::Chats = tl::types::messages::Chats {
        chats: vec![channel().into()],
    }
    .into();
    script.expect(resolve.clone(), Ok(data.to_bytes()));
    script.expect(get(71), Ok(response.to_bytes()));
    assert_eq!(read(Some(&name)).await, Evidence::Member);
    script.expect(resolve, Ok(data.to_bytes()));
    script.expect(get(71), absent());
    assert_eq!(read(Some(&name)).await, Evidence::NotMember);
    assert!(script.is_empty());
    assert_eq!(
        client
            .session
            .peer_ref(PeerId::channel(42).unwrap())
            .await
            .unwrap()
            .unwrap()
            .auth
            .hash(),
        37
    );
}
