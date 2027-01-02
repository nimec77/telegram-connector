use super::*;
use crate::telegram::client::client_fixture::{WireScript, stalled_client};
use crate::telegram::client::metadata_fixture::MetadataFixture;
use crate::telegram::types::sending::{SendFailure, SendFailureKind};
use crate::test_helpers::raw_tl_channel;
use grammers_mtsender::RpcError;
use std::sync::{Arc, Mutex};

fn group() -> tl::types::Channel {
    tl::types::Channel {
        left: true,
        megagroup: true,
        broadcast: false,
        access_hash: Some(71),
        join_request: true,
        ..raw_tl_channel(42, "Synthetic group", Some("fixture_alias"))
    }
}

fn name() -> Username {
    Username::new("Fixture_Alias").unwrap()
}

fn target() -> tl::enums::InputChannel {
    tl::types::InputChannel {
        channel_id: 42,
        access_hash: 71,
    }
    .into()
}

fn resolve(script: &WireScript, row: tl::types::Channel) {
    let resolved: tl::enums::contacts::ResolvedPeer = tl::types::contacts::ResolvedPeer {
        peer: tl::types::PeerChannel { channel_id: row.id }.into(),
        chats: vec![row.into()],
        users: vec![],
    }
    .into();
    script.expect(
        tl::functions::contacts::ResolveUsername {
            username: name().as_str().to_owned(),
            referer: None,
        }
        .to_bytes(),
        Ok(resolved.to_bytes()),
    );
}

fn read(script: &WireScript, reply: Result<Vec<u8>, InvocationError>) {
    script.expect(
        tl::functions::channels::GetChannels { id: vec![target()] }.to_bytes(),
        reply,
    );
}

fn rows(chats: Vec<tl::enums::Chat>) -> Vec<u8> {
    tl::enums::messages::Chats::from(tl::types::messages::Chats { chats }).to_bytes()
}

fn rpc(code: i32, name: &str) -> InvocationError {
    InvocationError::Rpc(RpcError {
        code,
        name: name.to_string(),
        value: None,
        caused_by: None,
    })
}

#[tokio::test]
async fn malformed_target_or_ineligible_resolution_does_not_spend_a_membership_read() {
    let (mut client, _runner, _dir) = stalled_client().await;
    client.send_adapter.fixture = Some(WireScript::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let forbidden = async || panic!("unexpected membership admission");
    for (id, alias) in [
        (i64::MAX, name()),
        (0, name()),
        (42, Username::new("1bad").unwrap()),
    ] {
        assert!(matches!(
            client.prepare_public_join(id, &alias, forbidden).await,
            Err(Error::InvalidInput(_))
        ));
    }
    for row in [
        tl::types::Channel { id: 43, ..group() },
        tl::types::Channel {
            min: true,
            ..group()
        },
        tl::types::Channel {
            monoforum: true,
            ..group()
        },
        tl::types::Channel {
            broadcast: true,
            ..group()
        },
        tl::types::Channel {
            megagroup: false,
            ..group()
        },
        tl::types::Channel {
            access_hash: Some(0),
            ..group()
        },
        tl::types::Channel {
            access_hash: None,
            ..group()
        },
        tl::types::Channel {
            username: None,
            ..group()
        },
        tl::types::Channel {
            scam: true,
            ..group()
        },
        tl::types::Channel {
            fake: true,
            ..group()
        },
        tl::types::Channel {
            subscription_until_date: Some(100),
            ..group()
        },
        tl::types::Channel {
            send_paid_messages_stars: Some(50),
            ..group()
        },
    ] {
        resolve(script, row);
        assert!(matches!(
            client.prepare_public_join(42, &name(), forbidden).await,
            Ok(JoinCheck::Unavailable)
        ));
        assert!(script.is_empty());
    }
    resolve(script, group());
    let denied = client
        .prepare_public_join(42, &name(), async || {
            Err(Error::RateLimit {
                retry_after_seconds: 7,
                detail: String::new(),
            })
        })
        .await;
    assert!(matches!(
        denied,
        Err(Error::RateLimit {
            retry_after_seconds: 7,
            ..
        })
    ));
    assert!(script.is_empty());
}

#[tokio::test]
async fn missing_changed_conflicting_or_forbidden_group_never_prepares_a_join() {
    let (mut client, _runner, _dir) = stalled_client().await;
    client.send_adapter.fixture = Some(WireScript::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let partial: tl::enums::messages::Chats = tl::types::messages::ChatsSlice {
        count: 2,
        chats: vec![group().into()],
    }
    .into();
    let forbidden = tl::types::ChannelForbidden {
        broadcast: false,
        megagroup: true,
        monoforum: false,
        id: 42,
        access_hash: 71,
        title: "hidden".into(),
        until_date: None,
    };
    let inactive = tl::types::Username {
        active: false,
        expired: true,
        editable: false,
        deletable: false,
        username: "fixture_alias".into(),
    };
    let banned =
        tl::enums::ChatBannedRights::from_bytes(&[0x18, 0x04, 0x12, 0x9f, 1, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
    let mut replies = vec![
        Err(rpc(400, "USER_NOT_PARTICIPANT")),
        Err(rpc(400, "CHANNEL_PRIVATE")),
        Ok(rows(vec![])),
        Ok(rows(vec![group().into(), group().into()])),
        Ok(rows(vec![forbidden.into()])),
        Ok(partial.to_bytes()),
    ];
    for row in [
        tl::types::Channel { id: 43, ..group() },
        tl::types::Channel {
            access_hash: Some(72),
            ..group()
        },
        tl::types::Channel {
            access_hash: None,
            ..group()
        },
        tl::types::Channel {
            min: true,
            ..group()
        },
        tl::types::Channel {
            username: Some("changed".into()),
            ..group()
        },
        tl::types::Channel {
            usernames: Some(vec![inactive.into()]),
            ..group()
        },
        tl::types::Channel {
            title: "changed".into(),
            ..group()
        },
        tl::types::Channel {
            join_request: false,
            ..group()
        },
        tl::types::Channel {
            creator: true,
            ..group()
        },
        tl::types::Channel {
            fake: true,
            ..group()
        },
        tl::types::Channel {
            banned_rights: Some(banned),
            ..group()
        },
    ] {
        replies.push(Ok(rows(vec![row.into()])));
    }
    for reply in replies {
        resolve(script, group());
        read(script, reply);
        assert!(matches!(
            client
                .prepare_public_join(42, &name(), async || Ok(()))
                .await,
            Ok(JoinCheck::Unavailable)
        ));
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn authenticated_member_skips_join_and_provider_limits_propagate() {
    let (mut client, _runner, _dir) = stalled_client().await;
    client.send_adapter.fixture = Some(WireScript::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let member = || tl::types::Channel {
        left: false,
        ..group()
    };
    let prepare = async || {
        client
            .prepare_public_join(42, &name(), async || Ok(()))
            .await
    };
    resolve(script, member());
    read(script, Ok(rows(vec![member().into()])));
    assert!(matches!(prepare().await, Ok(JoinCheck::Member)));
    resolve(script, member());
    read(script, Ok(rows(vec![group().into()])));
    assert!(matches!(prepare().await, Ok(JoinCheck::Unavailable)));
    resolve(script, group());
    read(script, Err(rpc(401, "SESSION_REVOKED")));
    assert!(matches!(prepare().await, Err(Error::Auth(_))));
    resolve(script, group());
    read(script, Err(rpc(420, "FLOOD_WAIT")));
    assert!(matches!(prepare().await, Err(Error::RateLimit { .. })));
    resolve(script, group());
    read(script, Err(InvocationError::Dropped("unavailable")));
    assert!(matches!(prepare().await, Err(Error::TelegramApi(_))));
    assert!(script.is_empty());
}

enum Gate {
    Allow,
    Deny,
    FailAfterEnqueue,
    StallAfterEnqueue,
}

#[async_trait::async_trait]
impl DispatchGate for Gate {
    async fn submit(&self, enqueue: &mut (dyn FnMut() + Send)) -> Result<(), SendFailure> {
        if !matches!(self, Self::Deny) {
            enqueue();
        }
        match self {
            Self::Allow => {
                enqueue(); // Even a faulty gate cannot dispatch twice.
                Ok(())
            }
            Self::StallAfterEnqueue => std::future::pending().await,
            Self::Deny | Self::FailAfterEnqueue => {
                Err(SendFailure::not_sent(SendFailureKind::SendForbidden, None))
            }
        }
    }
}

async fn ready(client: &TelegramClient) -> PublicJoin<'_> {
    let mut admitted = 0;
    let result = client
        .prepare_public_join(42, &name(), async || {
            admitted += 1;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(admitted, 1);
    let JoinCheck::Ready(join) = result else {
        panic!("full matching left supergroup was not prepared");
    };
    assert_eq!(join.title(), "Synthetic group");
    assert!(join.requires_approval());
    join
}

#[tokio::test]
async fn fresh_exact_peer_and_one_gated_mutation_produce_only_typed_join_results() {
    use tl::enums::messages::ChatInviteJoinResult as Response;
    let (mut client, _runner, _dir) = stalled_client().await;
    client.send_adapter.fixture = Some(WireScript::default());
    let script = client.send_adapter.fixture.as_ref().unwrap();
    let ok = Response::from(tl::types::messages::ChatInviteJoinResultOk {
        updates: tl::enums::Updates::TooLong,
    })
    .to_bytes();
    let webview = Response::from(tl::types::messages::ChatInviteJoinResultWebView {
        bot_id: 111,
        query_id: 1234,
        users: vec![],
    })
    .to_bytes();
    let flood = InvocationError::Rpc(RpcError {
        code: 420,
        name: "FLOOD_WAIT".into(),
        value: Some(60),
        caused_by: None,
    });
    for (reply, expected) in [
        (Ok(ok.clone()), JoinResult::Accepted),
        (Ok(webview), JoinResult::Manual),
        (
            Err(rpc(400, "INVITE_REQUEST_SENT")),
            JoinResult::PendingApproval,
        ),
        (
            Err(rpc(400, "USER_ALREADY_PARTICIPANT")),
            JoinResult::AlreadyMember,
        ),
        (Err(rpc(400, "CHANNEL_PRIVATE")), JoinResult::Refused),
        (Err(rpc(406, "CHANNEL_PRIVATE")), JoinResult::Refused),
        (
            Err(rpc(400, "CHANNEL_MONOFORUM_UNSUPPORTED")),
            JoinResult::Refused,
        ),
        (Err(rpc(400, "CHAT_INVALID")), JoinResult::Refused),
        (Err(rpc(400, "USER_CHANNELS_TOO_MUCH")), JoinResult::Refused),
        (Err(rpc(500, "CHANNEL_PRIVATE")), JoinResult::Unknown),
        (Err(rpc(401, "SESSION_REVOKED")), JoinResult::Revoked),
        (Err(rpc(406, "AUTH_KEY_DUPLICATED")), JoinResult::Revoked),
        (Err(flood), JoinResult::Flood(60)),
        (Err(rpc(500, "INVITE_REQUEST_SENT")), JoinResult::Unknown),
        (
            Err(rpc(400, "INVITE_REQUEST_SENT_EXTRA")),
            JoinResult::Unknown,
        ),
        (
            Err(rpc(500, "USER_ALREADY_PARTICIPANT")),
            JoinResult::Unknown,
        ),
        (Err(rpc(500, "FLOOD_WAIT")), JoinResult::Unknown),
        (
            Err(InvocationError::Dropped("reply lost")),
            JoinResult::Unknown,
        ),
        (Ok(vec![1, 2, 3]), JoinResult::Unknown),
        (Ok([ok, vec![0; 4]].concat()), JoinResult::Unknown),
    ] {
        resolve(script, group());
        read(script, Ok(rows(vec![group().into()])));
        let join = ready(&client).await;
        assert!(script.is_empty());
        script.expect(
            tl::functions::channels::JoinChannel { channel: target() }.to_bytes(),
            reply,
        );
        assert_eq!(
            join.submit(SendDeadline::new(3).unwrap(), &Gate::Allow)
                .await,
            expected
        );
        assert!(script.is_empty());
    }
}

#[tokio::test]
async fn pending_is_not_membership_until_a_new_read_confirms_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut client, _runner, _dir) = stalled_client().await;
    let joined = Arc::new(AtomicBool::new(false));
    client.set_metadata_fixture(MetadataFixture {
        dialogs: vec![group().into()],
        joined_after: Some(Arc::clone(&joined)),
        join_results: Some(Arc::new(Mutex::new([JoinResult::PendingApproval].into()))),
        ..Default::default()
    });
    let deadline = SendDeadline::new(2).unwrap();
    assert_eq!(
        ready(&client).await.submit(deadline, &Gate::Allow).await,
        JoinResult::PendingApproval
    );
    let observe = async || {
        client
            .supergroup_membership_evidence(42, Some(&name()), async || Ok(()))
            .await
            .unwrap()
    };
    assert_eq!(
        observe().await,
        ops_memberships::MembershipEvidence::NotMember
    );
    joined.store(true, Ordering::Release);
    assert_eq!(observe().await, ops_memberships::MembershipEvidence::Member);
    assert!(matches!(
        client
            .prepare_public_join(42, &name(), async || Ok(()))
            .await,
        Ok(JoinCheck::Member)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_pending_transport_receipt_never_renews_the_deadline_or_restarts_the_mutation() {
    use tokio::time::{Duration, Instant};
    for (delay, expected) in [
        (1, JoinResult::Accepted),
        (2, JoinResult::Unknown),
        (10, JoinResult::Unknown),
    ] {
        let deadline = SendDeadline::new(2).unwrap();
        let mut attempts = 0;
        let result = dispatch(deadline, &Gate::Allow, async {
            attempts += 1;
            tokio::time::sleep(Duration::from_secs(delay)).await;
            JoinResult::Accepted
        })
        .await;
        assert_eq!(attempts, 1);
        assert_eq!(result, expected);
        assert!(Instant::now() <= deadline.instant());
    }
}

#[tokio::test(start_paused = true)]
async fn fixture_obeys_dispatch_boundary_and_never_falls_through_to_network() {
    let (mut client, _runner, _dir) = stalled_client().await;
    client.send_adapter.fixture = Some(WireScript::default());
    let mut fixture = MetadataFixture {
        dialogs: vec![group().into()],
        ..Default::default()
    };
    client.set_metadata_fixture(fixture);
    let deadline = || SendDeadline::new(2).unwrap();
    let dispatch = async |client: &TelegramClient, deadline, gate: &Gate| {
        ready(client).await.submit(deadline, gate).await
    };
    assert_eq!(
        dispatch(&client, deadline(), &Gate::Allow).await,
        JoinResult::NotSubmitted
    );
    fixture = client.metadata_fixture.take().unwrap();
    let queue = Arc::new(Mutex::new(
        [
            JoinResult::Accepted,
            JoinResult::Manual,
            JoinResult::PendingApproval,
        ]
        .into(),
    ));
    fixture.join_results = Some(Arc::clone(&queue));
    client.set_metadata_fixture(fixture);
    assert_eq!(
        dispatch(&client, deadline(), &Gate::Deny).await,
        JoinResult::NotSubmitted
    );
    let expired = SendDeadline::at(tokio::time::Instant::now());
    assert_eq!(
        dispatch(&client, expired, &Gate::Allow).await,
        JoinResult::NotSubmitted
    );
    assert_eq!(
        dispatch(&client, deadline(), &Gate::FailAfterEnqueue).await,
        JoinResult::Unknown
    );
    assert_eq!(
        dispatch(&client, deadline(), &Gate::StallAfterEnqueue).await,
        JoinResult::Unknown
    );
    assert_eq!(
        dispatch(&client, deadline(), &Gate::Allow).await,
        JoinResult::PendingApproval
    );
    assert!(queue.lock().unwrap().is_empty());
}
