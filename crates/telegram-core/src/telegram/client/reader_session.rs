//! Session access for the shared SDK sender and the journal-aware update reader.

use grammers_mtsender::SenderPool;
use grammers_session::storages::{SqliteSession, SqliteSessionError};
use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session};
use std::sync::Arc;

pub(super) enum Mode {
    Standard,
    Login,
    Logout,
    Streams,
    #[cfg(feature = "recording-keepalive")]
    Recording(super::HomeKeepalive),
}

pub(super) fn sender_pool(session: Arc<SqliteSession>, api_id: i32, mode: Mode) -> SenderPool {
    if matches!(mode, Mode::Login | Mode::Logout) {
        return SenderPool::with_configuration(
            session,
            api_id,
            grammers_mtsender::ConnectionParams {
                retry_policy: Box::new(grammers_mtsender::NoRetries),
                ..Default::default()
            },
        );
    }
    if matches!(mode, Mode::Standard) {
        return SenderPool::new(session, api_id);
    }
    let pool = SenderPool::new(Arc::new(ReaderSession(session)), api_id);
    #[cfg(feature = "recording-keepalive")]
    if let Mode::Recording(control) = mode {
        let mut pool = pool;
        pool.runner.set_home_keepalive(control);
        return pool;
    }
    pool
}

/// SDK dialog iteration writes speculative channel positions. The native
/// reader acknowledges those positions directly in SQLite after journaling.
struct ReaderSession(Arc<SqliteSession>);

impl Session for ReaderSession {
    type Error = SqliteSessionError;

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        match update {
            UpdateState::Channel { .. } => Box::pin(std::future::ready(Ok(()))),
            other => self.0.set_update_state(other),
        }
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        self.0.updates_state()
    }

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        self.0.home_dc_id()
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.0.set_home_dc_id(dc_id)
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        self.0.dc_option(dc_id)
    }

    fn set_dc_option(&self, option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.0.set_dc_option(option)
    }

    fn peer(&self, id: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        self.0.peer(id)
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.0.cache_peer(peer)
    }

    fn cache_peers(&self, peers: Vec<PeerInfo>) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.0.cache_peers(peers)
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, SqliteSession, sender_pool};
    use grammers_session::Session as _;
    use grammers_session::types::{ChannelState, UpdateState, UpdatesState};
    use std::sync::Arc;

    #[tokio::test]
    async fn sdk_dialog_heads_leave_hosted_reader_checkpoints_unchanged() {
        for (mode, expected_pts) in [
            (Mode::Streams, 13),
            #[cfg(feature = "recording-keepalive")]
            (
                Mode::Recording(grammers_mtsender::HomeKeepalive::new(None)),
                13,
            ),
            (Mode::Standard, 99),
        ] {
            let session = Arc::new(SqliteSession::open(":memory:").await.expect("session"));
            let pool = sender_pool(session.clone(), 1, mode);
            session
                .set_update_state(UpdateState::All(UpdatesState {
                    pts: 12,
                    channels: vec![ChannelState { id: 42, pts: 13 }],
                    ..Default::default()
                }))
                .await
                .expect("reader acknowledged its journal batch");

            // DialogIter invokes this on the sender's session for each observed channel head.
            pool.handle
                .session
                .set_update_state(UpdateState::Channel { id: 42, pts: 99 })
                .await
                .expect("SDK dialog observation");
            let saved = session.updates_state().await.expect("persisted state");
            assert_eq!(saved.pts, 12);
            assert_eq!(
                saved.channels,
                [ChannelState {
                    id: 42,
                    pts: expected_pts
                }]
            );
        }
    }
}
