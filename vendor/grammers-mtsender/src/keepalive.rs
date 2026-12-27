//! Local extension for configuring a sender pool's home connection.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

const DEFAULT_SECONDS: u32 = 60;

/// Payload-free observations from one pool's home connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeepaliveEvent {
    Opened,
    Closed {
        unexpected: bool,
    },
    IoError,
    Read(usize),
    Write(usize),
    /// Interval between completed ping frame writes on this socket. Absent for the first ping.
    Ping {
        spacing: Option<Duration>,
    },
    Recording {
        interval_seconds: u32,
        active: bool,
    },
    FloodWait {
        retry_after_seconds: Option<u32>,
    },
    RpcError,
}

/// Shared control for a single pool. Its latest setting survives reconnections.
#[derive(Clone)]
pub struct HomeKeepalive {
    interval: watch::Sender<Option<u32>>,
    observer: Option<Arc<dyn Fn(KeepaliveEvent) + Send + Sync>>,
}

impl HomeKeepalive {
    /// Start with the normal 60-second interval. The optional observer runs
    /// inline on the sender and control paths and must never block.
    pub fn new(observer: Option<Arc<dyn Fn(KeepaliveEvent) + Send + Sync>>) -> Self {
        Self {
            interval: watch::channel(None).0,
            observer,
        }
    }

    /// Set the recording interval in seconds. None restores the default.
    /// Values outside 5..=60 also fall back to the default.
    pub fn set_recording(&self, seconds: Option<u32>) {
        let seconds = seconds.filter(|s| (5..=DEFAULT_SECONDS).contains(s));
        if self.interval.send_if_modified(|current| {
            if *current == seconds {
                return false;
            }
            *current = seconds;
            true
        }) {
            self.observe(KeepaliveEvent::Recording {
                interval_seconds: seconds.unwrap_or(DEFAULT_SECONDS),
                active: seconds.is_some(),
            });
        }
    }

    /// Effective interval for both open and future home connections.
    pub fn interval_seconds(&self) -> u32 {
        self.interval.borrow().unwrap_or(DEFAULT_SECONDS)
    }

    pub(crate) fn observe(&self, event: KeepaliveEvent) {
        if let Some(observer) = &self.observer {
            observer(event);
        }
    }
}

pub(crate) struct PingTimer {
    home: Option<HomeKeepalive>,
    interval: Option<watch::Receiver<Option<u32>>>,
    opened: Instant,
    last_ping: Option<Instant>,
    pending: bool,
}

impl PingTimer {
    pub(crate) fn new(home: Option<HomeKeepalive>) -> Self {
        let timer = Self {
            opened: Instant::now(),
            last_ping: None,
            pending: false,
            interval: home.as_ref().map(|control| control.interval.subscribe()),
            home,
        };
        timer.observe(KeepaliveEvent::Opened);
        timer
    }

    pub(crate) fn begin_auth(&mut self) {
        // Keep the plain key exchange on its original cadence.
        self.interval = None;
    }

    pub(crate) fn authenticated(&mut self) {
        self.opened = Instant::now();
        self.last_ping = None;
        self.interval = self
            .home
            .as_ref()
            .map(|control| control.interval.subscribe());
    }

    pub(crate) async fn wait(&mut self) {
        if self.pending {
            // Reads and partial writes must continue, but another timer cannot
            // fire until the entire pending ping frame is on the socket.
            return std::future::pending().await;
        }
        // Recalculate from the previous write (or open) even when the
        // interval changes. Repeated changes cannot defer pings indefinitely.
        let base = self.last_ping.unwrap_or(self.opened);
        let Some(interval) = &mut self.interval else {
            return sleep_until(base + Duration::from_secs(DEFAULT_SECONDS.into())).await;
        };
        loop {
            let seconds = interval.borrow_and_update().unwrap_or(DEFAULT_SECONDS);
            tokio::select! {
                biased;
                // The sender above keeps this channel open.
                _ = interval.changed() => continue,
                _ = sleep_until(base + Duration::from_secs(seconds.into())) => return,
            }
        }
    }

    /// Return true when the request needs a completion notification.
    pub(crate) fn enqueued(&mut self) -> bool {
        if self.interval.is_some() {
            self.pending = true;
        } else {
            // Other pools, secondary DCs and key exchange retain upstream timing.
            self.last_ping = Some(Instant::now());
        }
        self.pending
    }

    pub(crate) fn written(&mut self) {
        self.pending = false;
        let now = Instant::now();
        let spacing = self.last_ping.replace(now).map(|last| now - last);
        self.observe(KeepaliveEvent::Ping { spacing });
    }

    pub(crate) fn observe(&self, event: KeepaliveEvent) {
        if let Some(control) = &self.home {
            control.observe(event);
        }
    }

    pub(crate) fn close(&mut self, unexpected: bool) {
        self.interval = None;
        if let Some(control) = self.home.take() {
            control.observe(KeepaliveEvent::Closed { unexpected });
        }
    }
}

impl Drop for PingTimer {
    fn drop(&mut self) {
        // Includes cancellation, explicit DC disconnect and pool shutdown.
        self.close(false);
    }
}
