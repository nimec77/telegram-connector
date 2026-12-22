#[test]
fn diagnostic_pool_supplies_timestamped_items() {
    use crate::streams::UpdateInbox;
    use grammers_mtsender::SenderPool;
    use grammers_session::storages::MemorySession;
    use std::sync::Arc;

    let pool = SenderPool::new(Arc::new(MemorySession::default()), 1);
    assert!(matches!(
        UpdateInbox::from(pool.updates),
        UpdateInbox::Timed(_)
    ));
}

#[tokio::test]
async fn diagnostic_sender_marks_a_completed_loopback_read() {
    use grammers_client::tl;
    use grammers_client::tl::Serializable as _;
    use grammers_mtproto::transport::Abridged;
    use grammers_mtproto::{DequeBuffer, MsgId, mtp};
    use grammers_mtsender::{Sender, ServerAddr};
    use grammers_session::updates::UpdatesLike;
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    // Decode one synthetic update. No live account, protocol keys or external network.
    struct Fixture;
    impl mtp::Mtp for Fixture {
        fn push(&mut self, _: &mut DequeBuffer<u8>, _: &[u8]) -> Option<MsgId> {
            None
        }
        fn finalize(&mut self, _: &mut DequeBuffer<u8>) -> Option<MsgId> {
            None
        }
        fn deserialize(
            &mut self,
            payload: &mut [u8],
        ) -> Result<Vec<mtp::Deserialization>, mtp::DeserializeError> {
            Ok(vec![mtp::Deserialization::Update(payload.to_vec())])
        }
    }
    let fixture = async {
        let socket = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
        let address = socket.local_addr().expect("address");
        let mut sender = Sender::connect(Abridged::new(), Fixture, ServerAddr::Tcp { address })
            .await
            .expect("connect to test listener");
        let (mut peer, _) = socket.accept().await.expect("accept sender");
        let body = tl::enums::Updates::UpdateShortChatMessage(tl::types::UpdateShortChatMessage {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            id: 17,
            chat_id: 42,
            from_id: 6,
            date: 1_700_000_000,
            pts: 5,
            pts_count: 1,
            message: "local loopback".into(),
            fwd_from: None,
            via_bot_id: None,
            reply_to: None,
            entities: None,
            ttl_period: None,
        })
        .to_bytes();
        assert_eq!(body.len() % 4, 0);
        assert!(body.len() / 4 < 127);
        let before = Instant::now();
        peer.write_all(&[(body.len() / 4) as u8])
            .await
            .expect("write the abridged frame length");
        let (updates, read) = sender.step_timed().await.expect("read the prefix");
        let (_, at) = read.expect("socket read stamp");
        assert!(updates.is_empty());
        assert!(before <= at && at <= Instant::now());
        let sent_body = Instant::now();
        peer.write_all(&body).await.expect("complete the frame");
        loop {
            let (updates, read) = sender.step_timed().await.expect("read frame payload");
            if updates.is_empty() {
                continue;
            }
            assert!(matches!(
                updates.as_slice(),
                [UpdatesLike::Updates(tl::enums::Updates::UpdateShortChatMessage(chat))] if chat.id == 17 && chat.chat_id == 42
            ));
            let (_, received) = read.expect("read completing the frame");
            assert!(sent_body <= received && received <= Instant::now());
            break;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), fixture)
        .await
        .expect("bounded socket test");
}
