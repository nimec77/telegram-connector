//! Real sender, timer and TCP socket. The local peer supplies synthetic MTP
//! results in place of a Telegram session. No credentials or external traffic.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant as RealInstant};

use grammers_client::tl::{self, Deserializable, Identifiable, Serializable};
use grammers_mtproto::{DequeBuffer, MsgId, mtp, transport};
use grammers_mtsender::{HomeKeepalive, KeepaliveEvent, Sender, ServerAddr};
use grammers_session::updates::UpdatesLike;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{self, Instant};

type Event = KeepaliveEvent;
type TestSender = Sender<transport::Intermediate, FixtureMtp>;

fn observe() -> (HomeKeepalive, mpsc::UnboundedReceiver<Event>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let control = HomeKeepalive::new(Some(Arc::new(move |event| {
        let _ = tx.send(event);
    })));
    (control, rx)
}

// Keep Tokio from auto-advancing to the next ping while the OS delivers
// loopback traffic. Bound this separately from the paused monotonic clock.
async fn io<T>(work: impl Future<Output = T>) -> T {
    tokio::pin!(work);
    let start = RealInstant::now();
    loop {
        tokio::select! {
            biased;
            value = &mut work => return value,
            _ = tokio::task::yield_now() => assert!(start.elapsed() < Duration::from_secs(3)),
        }
    }
}

async fn open(control: Option<HomeKeepalive>) -> (TestSender, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
    let addr = ServerAddr::Tcp {
        address: listener.local_addr().expect("local endpoint"),
    };
    let sender = Sender::connect_with_keepalive(
        transport::Intermediate::new(),
        FixtureMtp::default(),
        addr,
        control,
    )
    .await
    .expect("open sender");
    let (peer, _) = listener.accept().await.expect("local peer");
    (sender, peer)
}

#[derive(Default)]
struct FixtureMtp {
    request: Option<MsgId>,
}

impl mtp::Mtp for FixtureMtp {
    fn push(&mut self, buffer: &mut DequeBuffer<u8>, request: &[u8]) -> Option<MsgId> {
        let id = mtp::Plain::new().push(buffer, request)?;
        self.request = Some(id);
        Some(id)
    }

    fn finalize(&mut self, buffer: &mut DequeBuffer<u8>) -> Option<MsgId> {
        mtp::Plain::new().finalize(buffer)
    }

    fn deserialize(
        &mut self,
        payload: &mut [u8],
    ) -> Result<Vec<mtp::Deserialization>, mtp::DeserializeError> {
        let result = match self.request.take() {
            Some(msg_id) if payload.starts_with(b"bad!") => {
                mtp::Deserialization::BadMessage(mtp::BadMessage {
                    msg_id,
                    code: i32::from_bytes(&payload[4..])?,
                })
            }
            Some(msg_id) => mtp::Deserialization::RpcError(mtp::RpcResultError {
                msg_id,
                error: tl::types::RpcError::from_bytes(payload)?,
            }),
            None => mtp::Deserialization::Update(payload.to_vec()),
        };
        Ok(vec![result])
    }
}

async fn deliver(peer: &mut TcpStream, body: Vec<u8>) -> usize {
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend(body);
    peer.write_all(&frame).await.expect("send incoming frame");
    frame.len()
}

async fn packet(peer: &mut TcpStream, first: bool) -> Vec<u8> {
    if first {
        assert_eq!(
            peer.read_u32_le().await.expect("transport tag"),
            0xeeee_eeee
        );
    }
    let size = peer.read_u32_le().await.expect("packet length");
    assert!(size < 4096);
    let mut bytes = vec![0; size as usize];
    peer.read_exact(&mut bytes).await.expect("packet");
    bytes
}

async fn ping(sender: &mut TestSender, peer: &mut TcpStream, first: bool, expected_delay: u64) {
    let start = Instant::now();
    sender.step().await.expect("enqueue ping");
    assert_eq!(start.elapsed(), Duration::from_secs(expected_delay));
    io(sender.step()).await.expect("write ping");
    let bytes = io(packet(peer, first)).await;
    // The plain MTProto header occupies 20 bytes.
    assert_eq!(
        u32::from_bytes(&bytes[20..]).unwrap(),
        tl::functions::PingDelayDisconnect::CONSTRUCTOR_ID
    );
    let request = tl::functions::PingDelayDisconnect::from_bytes(&bytes[24..]).expect("ping");
    assert_eq!(request.disconnect_delay, 75);
}

#[tokio::test(start_paused = true)]
async fn first_and_subsequent_pings_use_the_active_interval_without_catching_up() {
    let (control, mut events) = observe();
    control.set_recording(Some(5));
    let (mut sender, mut peer) = open(Some(control)).await;
    ping(&mut sender, &mut peer, true, 5).await;
    ping(&mut sender, &mut peer, false, 5).await;
    time::advance(Duration::from_secs(22)).await;
    ping(&mut sender, &mut peer, false, 0).await;
    ping(&mut sender, &mut peer, false, 5).await;
    sender.disconnect().await.expect("planned disconnect");
    drop(sender);
    assert_eq!(
        events.try_recv(),
        Ok(Event::Recording {
            interval_seconds: 5,
            active: true
        })
    );
    assert_eq!(events.try_recv(), Ok(Event::Opened));
    for (spacing, written) in [(None, 44), (Some(5), 40), (Some(22), 40), (Some(5), 40)] {
        assert_eq!(events.try_recv(), Ok(Event::Write(written)));
        assert_eq!(
            events.try_recv(),
            Ok(Event::Ping {
                spacing: spacing.map(Duration::from_secs)
            })
        );
    }
    assert_eq!(events.try_recv(), Ok(Event::Closed { unexpected: false }));
    assert!(events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn warm_recording_changes_wake_the_timer_without_postponing_it_on_each_selection() {
    let control = HomeKeepalive::new(None);
    let (mut sender, mut peer) = open(Some(control.clone())).await;
    let start = Instant::now();
    let change = async {
        time::sleep(Duration::from_secs(2)).await;
        control.set_recording(Some(5));
        time::sleep(Duration::from_secs(2)).await;
        control.set_recording(Some(5));
    };
    tokio::join!(change, ping(&mut sender, &mut peer, true, 5));
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    time::advance(Duration::from_secs(3)).await;
    control.set_recording(None);
    ping(&mut sender, &mut peer, false, 57).await;
    control.set_recording(Some(60));
    ping(&mut sender, &mut peer, false, 60).await;
}

#[tokio::test(start_paused = true)]
async fn simultaneous_accounts_keep_independent_deadlines() {
    let active = HomeKeepalive::new(None);
    let idle = HomeKeepalive::new(None);
    let (mut first, mut first_peer) = open(Some(active.clone())).await;
    let (mut second, mut second_peer) = open(Some(idle)).await;
    active.set_recording(Some(5));
    tokio::join!(
        ping(&mut first, &mut first_peer, true, 5),
        ping(&mut second, &mut second_peer, true, 60),
    );
}

#[tokio::test(start_paused = true)]
async fn unsolicited_updates_arrive_without_a_write_or_a_ping() {
    let (control, mut events) = observe();
    control.set_recording(Some(5));
    let (mut sender, mut peer) = open(Some(control)).await;
    let start = Instant::now();
    let update = tl::enums::Updates::Updates(tl::types::Updates {
        updates: vec![],
        users: vec![],
        chats: vec![],
        date: 1,
        seq: 42,
    });
    let read = deliver(&mut peer, update.to_bytes()).await;
    let updates = io(sender.step()).await.expect("update");
    assert!(matches!(updates.as_slice(), [UpdatesLike::Updates(value)] if *value == update));
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(matches!(events.try_recv(), Ok(Event::Recording { .. })));
    assert_eq!(events.try_recv(), Ok(Event::Opened));
    assert_eq!(events.try_recv(), Ok(Event::Read(read)));
    assert!(events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn rpc_errors_are_categorized_before_retries_and_without_payloads() {
    let (control, mut events) = observe();
    let (mut sender, mut peer) = open(Some(control)).await;
    assert_eq!(events.try_recv(), Ok(Event::Opened));
    for (index, (code, message, expected)) in [
        (
            420,
            "FLOOD_WAIT_17",
            Event::FloodWait {
                retry_after_seconds: Some(17),
            },
        ),
        (
            420,
            "FLOOD_PREMIUM_WAIT",
            Event::FloodWait {
                retry_after_seconds: None,
            },
        ),
        (420, "UNRELATED_23", Event::RpcError),
        (403, "PRIVATE_DETAIL_321", Event::RpcError),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = async {
            packet(&mut peer, index == 0).await;
            deliver(
                &mut peer,
                tl::types::RpcError {
                    error_code: code,
                    error_message: message.into(),
                }
                .to_bytes(),
            )
            .await
        };
        let request = tl::functions::help::GetConfig {};
        let (read, result) = io(async { tokio::join!(reply, sender.invoke(&request)) }).await;
        assert!(
            matches!(result, Err(grammers_mtsender::InvocationError::Rpc(error)) if error.code == code)
        );
        assert!(matches!(events.try_recv(), Ok(Event::Write(_))));
        assert_eq!(events.try_recv(), Ok(Event::Read(read)));
        assert_eq!(events.try_recv(), Ok(expected));
    }
}

#[tokio::test(start_paused = true)]
async fn bad_message_recovery_never_resubmits_a_public_join() {
    use grammers_mtsender::InvocationError;

    let bad_message = |code: i32| [*b"bad!", code.to_le_bytes()].concat();
    for code in [16, 17, 48] {
        let (mut sender, mut peer) = open(None).await;
        let join = tl::functions::channels::JoinChannel {
            channel: tl::types::InputChannel {
                channel_id: 42,
                access_hash: 71,
            }
            .into(),
        };
        let reject = async {
            assert_eq!(&packet(&mut peer, true).await[20..], join.to_bytes());
            deliver(&mut peer, bad_message(code)).await;
            packet(&mut peer, false).await;
            panic!("sender retried a public join on MTProto error {code}");
        };
        let result = io(async {
            tokio::select! {
                result = sender.invoke(&join) => result,
                () = reject => unreachable!(),
            }
        })
        .await;
        assert!(matches!(result, Err(InvocationError::Dropped(_))));

        // The same sender still recovers an ordinary read on the same signal.
        let read = tl::functions::help::GetConfig {};
        let retry = async {
            for error in [code, 32] {
                assert_eq!(&packet(&mut peer, false).await[20..], read.to_bytes());
                deliver(&mut peer, bad_message(error)).await;
            }
        };
        let ((), result) = io(async { tokio::join!(retry, sender.invoke(&read)) }).await;
        assert!(matches!(result, Err(InvocationError::Dropped(_))));
    }
}

#[tokio::test(start_paused = true)]
async fn pool_observes_only_home_socket_and_reapplies_interval_on_reconnect() {
    use grammers_mtsender::{ConnectionParams, SenderPool};
    use grammers_session::Session;
    use grammers_session::storages::MemorySession;
    use grammers_session::types::DcOption;

    let session = Arc::new(MemorySession::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
    let port = listener.local_addr().expect("endpoint").port();
    session.set_home_dc_id(1).await.expect("home");
    for id in [1, 2] {
        session
            .set_dc_option(&DcOption {
                id,
                ipv4: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port),
                ipv6: std::net::SocketAddrV6::new(std::net::Ipv6Addr::LOCALHOST, port, 0, 0),
                auth_key: Some([1; 256]),
            })
            .await
            .expect("loopback DC");
    }
    let (control, mut events) = observe();
    control.set_recording(Some(5));
    assert!(matches!(events.try_recv(), Ok(Event::Recording { .. })));
    let mut pool = SenderPool::with_configuration(
        session,
        1,
        ConnectionParams {
            transport: Box::new(|| Box::new(transport::Intermediate::new())),
            ..Default::default()
        },
    );
    pool.runner.set_home_keepalive(control);
    let runner = tokio::spawn(pool.runner.run());

    // Hold InitConnection open on each socket. The pool's own encrypted
    // sender has no other traffic pending, so its next frame is the ping.
    for dc in [2, 1, 1] {
        let handle = pool.handle.clone();
        let rpc = tokio::spawn(async move { handle.raw_invoke_in_dc(dc, vec![0; 4]).await });
        let (mut peer, _) = io(listener.accept()).await.expect("accept DC");
        io(packet(&mut peer, true)).await;
        if dc == 1 {
            assert_eq!(events.try_recv(), Ok(Event::Opened));
            assert!(matches!(events.try_recv(), Ok(Event::Write(_))));
        }
        let delay = if dc == 1 { 5 } else { 60 };
        time::advance(Duration::from_secs(delay - 1)).await;
        tokio::task::yield_now().await;
        assert!(
            matches!(peer.try_read(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
        );
        time::advance(Duration::from_secs(1)).await;
        io(packet(&mut peer, false)).await;
        if dc == 1 {
            assert!(matches!(events.try_recv(), Ok(Event::Write(_))));
            assert_eq!(events.try_recv(), Ok(Event::Ping { spacing: None }));
        }

        drop(peer);
        assert!(io(rpc).await.expect("sender invocation").is_err());
        if dc == 1 {
            assert_eq!(events.try_recv(), Ok(Event::IoError));
            assert_eq!(events.try_recv(), Ok(Event::Closed { unexpected: true }));
        }
        assert!(events.try_recv().is_err());
    }
    assert!(pool.handle.quit());
    io(runner).await.expect("runner stopped");
}

#[tokio::test(start_paused = true)]
async fn cancellation_drops_the_pending_timer_and_reports_one_planned_close() {
    let (control, mut events) = observe();
    let (mut sender, mut peer) = open(Some(control)).await;
    let waiting = tokio::spawn(async move { sender.step().await });
    tokio::task::yield_now().await;
    waiting.abort();
    assert!(waiting.await.expect_err("cancelled").is_cancelled());
    time::advance(Duration::from_secs(90)).await;
    assert_eq!(io(peer.read(&mut [0])).await.expect("closed"), 0);
    assert_eq!(events.try_recv(), Ok(Event::Opened));
    assert_eq!(events.try_recv(), Ok(Event::Closed { unexpected: false }));
    assert!(events.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_stalled_ping_write_cannot_queue_a_burst_or_report_a_fictitious_interval() {
    let (control, mut events) = observe();
    control.set_recording(Some(5));
    let (mut sender, mut peer) = open(Some(control)).await;
    ping(&mut sender, &mut peer, true, 5).await;
    while events.try_recv().is_ok() {}
    sender.step().await.expect("second ping due");
    // Hold the frame locally past three more deadlines. A queued request
    // has not reached the socket and cannot establish an actual spacing.
    time::advance(Duration::from_secs(17)).await;
    assert!(
        events.try_recv().is_err(),
        "unwritten ping reported as sent"
    );
    io(sender.step()).await.expect("complete delayed frame");
    io(packet(&mut peer, false)).await;
    assert_eq!(events.try_recv(), Ok(Event::Write(40)));
    assert_eq!(
        events.try_recv(),
        Ok(Event::Ping {
            spacing: Some(Duration::from_secs(22))
        })
    );
    ping(&mut sender, &mut peer, false, 5).await;
}
