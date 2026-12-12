//! Bounded request ownership shared by admission, handlers, and the writer.
use crate::config::ServerConfig;
use crate::mcp::observability::SessionMetrics;
use rmcp::model::{ErrorCode, ErrorData, ProgressToken, RequestId};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use telegram_core::deadline::DrainDeadline;
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::Instant;

pub(super) struct Operation {
    pub external_id: RequestId,
    pub sdk_id: RequestId,
    pub token: Option<ProgressToken>,
    pub bootstrap: bool,
    pub terminal_accepted: AtomicBool,
    pub cancelled: watch::Sender<bool>,
    pub last_progress: Mutex<f64>,
}
impl Operation {
    pub async fn cancelled(&self) {
        let mut rx = self.cancelled.subscribe();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Running,
    Draining(Instant),
    Stopped,
}

pub(super) struct State {
    pub config: ServerConfig,
    pub metrics: Arc<SessionMetrics>,
    next_id: AtomicU64,
    pub operations: Mutex<HashMap<RequestId, Arc<Operation>>>,
    pub phase: watch::Sender<Phase>,
    pub first_drain_deadline: DrainDeadline,
    admission_closed: AtomicBool,
    pub changed: Notify,
    pub write_gate: Arc<Mutex<()>>,
    // The write gate bounds this slot to one terminal frame, including a frame
    // fully accepted by AsyncWrite whose SDK flush has not settled yet.
    pub terminal_frame: std::sync::Mutex<Option<Arc<Operation>>>,
    pub failure: Mutex<Option<std::io::Error>>,
}
impl State {
    pub fn new(config: ServerConfig, metrics: Arc<SessionMetrics>) -> Arc<Self> {
        Arc::new(Self {
            config,
            metrics,
            next_id: AtomicU64::new(0),
            operations: Mutex::new(HashMap::new()),
            phase: watch::channel(Phase::Running).0,
            first_drain_deadline: DrainDeadline::default(),
            admission_closed: AtomicBool::new(false),
            changed: Notify::new(),
            write_gate: Arc::new(Mutex::new(())),
            terminal_frame: std::sync::Mutex::new(None),
            failure: Mutex::new(None),
        })
    }
    pub fn drain(&self) {
        self.admission_closed.store(true, Ordering::Release);
        self.input_eof();
        self.changed.notify_waiters();
    }
    // Physical EOF starts the deadline independently of a blocked bootstrap
    // write. Already-buffered input remains admissible until consumed EOF.
    pub fn input_eof(&self) {
        self.phase.send_if_modified(|phase| {
            if matches!(phase, Phase::Running) {
                let deadline =
                    Instant::now() + Duration::from_secs(self.config.shutdown_timeout_seconds);
                let deadline = self.first_drain_deadline.start(deadline);
                *phase = Phase::Draining(deadline);
                true
            } else {
                false
            }
        });
    }
    pub fn stopping(&self) -> bool {
        !matches!(*self.phase.borrow(), Phase::Running)
    }
    pub async fn admit(
        &self,
        id: RequestId,
        token: Option<ProgressToken>,
        bootstrap: bool,
    ) -> Result<Arc<Operation>, ErrorData> {
        let mut entries = self.operations.lock().await;
        // The writer holds this barrier across nonblocking poll_write and the
        // acceptance mark, so even another thread cannot admit between them.
        let _acceptance = self
            .terminal_frame
            .lock()
            .map_err(|_| ErrorData::internal_error("Output completion state unavailable", None))?;
        entries.retain(|_, operation| !operation.terminal_accepted.load(Ordering::Acquire));
        if self.admission_closed.load(Ordering::Acquire)
            || matches!(*self.phase.borrow(), Phase::Stopped)
            || entries.len() >= self.config.max_in_flight_requests
        {
            return Err(ErrorData::new(
                ErrorCode(1001),
                "Server is busy or draining",
                None,
            ));
        }
        if entries
            .values()
            .any(|operation| operation.external_id == id)
        {
            return Err(ErrorData::invalid_request(
                "Request ID is already active",
                None,
            ));
        }
        if let Some(token) = &token
            && entries
                .values()
                .any(|entry| entry.token.as_ref() == Some(token))
        {
            return Err(ErrorData::invalid_params(
                "Progress token is already active",
                None,
            ));
        }
        // Never recycle SDK identities, even after cancellation. Exhaustion fails
        // admission instead of letting an ancient queued item match new work.
        let generation = self
            .next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| ErrorData::internal_error("Request identity exhausted", None))?;
        let operation = Arc::new(Operation {
            external_id: id,
            sdk_id: RequestId::String(format!("operation-{generation}").into()),
            token,
            bootstrap,
            terminal_accepted: AtomicBool::new(false),
            cancelled: watch::channel(false).0,
            last_progress: Mutex::new(f64::NEG_INFINITY),
        });
        entries.insert(operation.sdk_id.clone(), Arc::clone(&operation));
        Ok(operation)
    }
    pub async fn finish(&self, operation: &Arc<Operation>) {
        let mut entries = self.operations.lock().await;
        if entries
            .get(&operation.sdk_id)
            .is_some_and(|current| Arc::ptr_eq(current, operation))
        {
            entries.remove(&operation.sdk_id);
        }
        if let Ok(mut frame) = self.terminal_frame.lock()
            && frame
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, operation))
        {
            frame.take();
        }
        // A committed write still owns its original handle after cancellation.
        operation.cancelled.send_replace(true);
        self.changed.notify_waiters();
    }
    pub async fn cancel(&self, id: &RequestId) -> Option<RequestId> {
        let mut entries = self.operations.lock().await;
        let sdk_id = entries
            .values()
            .find(|operation| &operation.external_id == id)
            .map(|operation| operation.sdk_id.clone())?;
        if let Some(operation) = entries.remove(&sdk_id) {
            operation.cancelled.send_replace(true);
            self.metrics
                .discard_request(&sdk_id.clone().into_json_value().to_string());
        }
        self.changed.notify_waiters();
        Some(sdk_id)
    }
    pub async fn fail(&self, error: std::io::Error) {
        let mut failure = self.failure.lock().await;
        if failure.is_none() {
            *failure = Some(error);
        }
        drop(failure);
        self.stop().await;
    }
    pub async fn stop(&self) {
        self.admission_closed.store(true, Ordering::Release);
        self.phase.send_replace(Phase::Stopped);
        for (id, operation) in self.operations.lock().await.drain() {
            operation.cancelled.send_replace(true);
            self.metrics
                .discard_request(&id.into_json_value().to_string());
        }
        if let Ok(mut frame) = self.terminal_frame.lock()
            && let Some(operation) = frame.take()
        {
            // Admission may already have retired an accepted response while its
            // SDK flush still owns metrics. Shutdown must release that entry too.
            operation.cancelled.send_replace(true);
            self.metrics
                .discard_request(&operation.sdk_id.clone().into_json_value().to_string());
        }
        self.changed.notify_waiters();
    }
    pub async fn stopped(&self) {
        let mut rx = self.phase.subscribe();
        loop {
            let phase = *rx.borrow_and_update();
            match phase {
                Phase::Stopped => return,
                Phase::Draining(deadline) => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => { self.stop().await; return; }
                        result = rx.changed() => { if result.is_err() { return; } }
                    }
                }
                Phase::Running => {
                    if rx.changed().await.is_err() {
                        return;
                    }
                }
            }
        }
    }
    pub async fn drained(&self) {
        let mut rx = self.phase.subscribe();
        loop {
            let changed = self.changed.notified();
            if self.admission_closed.load(Ordering::Acquire)
                && self.operations.lock().await.is_empty()
                && self
                    .terminal_frame
                    .lock()
                    .is_ok_and(|frame| frame.is_none())
            {
                return;
            }
            tokio::select! {
                _ = changed => {}
                _ = self.stopped() => return,
                _ = rx.changed() => {}
            }
        }
    }
}
