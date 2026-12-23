//! `ModbusServer` TCP admission and sequential request execution.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rusty_modbus_core::server::{Destination, Reply, refuse};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_tcp::config::TcpServerConfig;
use rusty_modbus_tcp::listener::TcpServerListener;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use rusty_modbus_types::{MAX_PDU_SIZE, MbapHeader, UnitId};
use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use tracing::{debug, info, trace, warn};

use crate::config::ServerConfig;
use crate::error::{ServerConfigError, ServerError};
use crate::lifecycle::{ServerLifecycle, ServerMetrics, ShutdownOutcome};
use crate::serve::serve;
use crate::store::AsyncStore;
use crate::units::Units;

const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(10);
const ACCEPT_BACKOFF_MAXIMUM: Duration = Duration::from_secs(1);
/// The longest time that a connection reads and drops requests when the server stops.
const DISCARD_LIMIT: Duration = Duration::from_millis(10);

/// A Modbus server on TCP, for one or more units.
///
/// [`Units`] says which requests it answers, and with whose data. The requests of one
/// connection run one after the other, those of different connections at the same time.
///
/// [`Self::stop`] closes listener admission, drains admitted sequential
/// requests, and joins connection tasks. Dropping the server instead aborts its
/// supervisor without waiting; `Drop` does not guarantee graceful completion or
/// immediate rebinding of the listen address.
pub struct ModbusServer<S: AsyncStore> {
    config: ServerConfig,
    units: Arc<Units<S>>,
    local_addr: SocketAddr,
    lifecycle: Arc<ServerLifecycle>,
}

impl<S: AsyncStore + 'static> ModbusServer<S> {
    /// Validate configuration, bind the listen address, and start the supervisor.
    ///
    /// `units` is a [`Units`], or the `Arc` of a store for a server with one unit. That is
    /// then unit 1 and the device itself, with the default identification.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError::InvalidConfig`] before bind when a required limit
    /// is zero or there is no unit. Returns [`ServerError::Bind`] if the validated address
    /// cannot be bound.
    #[tracing::instrument(level = "debug", skip_all, fields(addr = %config.listen_addr))]
    pub async fn start(
        config: ServerConfig,
        units: impl Into<Units<S>>,
    ) -> Result<Self, ServerError> {
        let units = Arc::new(units.into());
        config.validate()?;
        if units.is_empty() {
            return Err(ServerConfigError::NoUnits.into());
        }

        let tcp_config = TcpServerConfig {
            max_connections: config.max_connections,
            ..config.tcp_config.clone()
        };

        let listener = TcpServerListener::bind(config.listen_addr, tcp_config)
            .await
            .map_err(|error| match error {
                rusty_modbus_tcp::TransportError::Io(io) => ServerError::Bind(io),
                other => ServerError::Transport(other),
            })?;

        let local_addr = listener.local_addr().map_err(|error| match error {
            rusty_modbus_tcp::TransportError::Io(io) => ServerError::Bind(io),
            other => ServerError::Transport(other),
        })?;
        info!(addr = %local_addr, "Modbus server listening");

        let lifecycle = ServerLifecycle::new(listener.metrics());
        let supervisor = tokio::spawn(supervise(
            listener,
            Arc::clone(&units),
            Arc::clone(&lifecycle),
            lifecycle.shutdown_receiver(),
        ));
        lifecycle.install_supervisor(supervisor);

        Ok(Self {
            config,
            units,
            local_addr,
            lifecycle,
        })
    }

    /// Stop admission and wait for the stable shutdown outcome.
    ///
    /// The first call records one absolute deadline. Concurrent and later calls
    /// wait for or return the same outcome. Cancelling a caller does not cancel
    /// the shutdown coordinator. At the deadline, Tokio aborts unfinished tasks
    /// and the supervisor joins them before returning [`ShutdownOutcome::Forced`].
    /// Tokio task abort is cooperative, so a future that does not yield can delay
    /// completion beyond the deadline.
    pub async fn stop(&self) -> ShutdownOutcome {
        info!(addr = %self.local_addr, "stopping Modbus server");
        self.lifecycle.shutdown(self.config.shutdown_timeout).await
    }

    /// Collect the current server counters.
    #[must_use]
    pub fn metrics(&self) -> ServerMetrics {
        self.lifecycle.metrics()
    }

    /// The units that the server serves.
    #[must_use]
    pub fn units(&self) -> &Units<S> {
        &self.units
    }

    /// Local address the server is bound to.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl<S: AsyncStore> Drop for ModbusServer<S> {
    fn drop(&mut self) {
        self.lifecycle.abort_owned_tasks();
    }
}

impl<S: AsyncStore> std::fmt::Debug for ModbusServer<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModbusServer")
            .field("addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

async fn supervise<S: AsyncStore + 'static>(
    listener: TcpServerListener,
    units: Arc<Units<S>>,
    lifecycle: Arc<ServerLifecycle>,
    mut shutdown_rx: watch::Receiver<Option<Instant>>,
) -> ShutdownOutcome {
    let mut connections = JoinSet::new();
    let mut backoff = AcceptBackoff::new();

    let deadline = loop {
        if let Some(deadline) = lifecycle.shutdown_deadline() {
            break deadline;
        }

        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() {
                    warn!("Modbus server shutdown channel closed");
                }
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(result) = joined {
                    report_connection_result(result);
                }
            }
            result = listener.accept() => {
                match result {
                    Ok((sink, stream, peer_addr, guard)) => {
                        backoff.reset();
                        // This state read shares the seal lock, so an accepted
                        // socket is either admitted before the seal or dropped.
                        if lifecycle.shutdown_deadline().is_some() {
                            drop((sink, stream, guard));
                            continue;
                        }
                        debug!(peer_addr = %peer_addr, "accepted Modbus server connection");
                        let connection_units = Arc::clone(&units);
                        let connection_lifecycle = Arc::clone(&lifecycle);
                        connections.spawn(async move {
                            let _guard = guard;
                            handle_connection(
                                sink,
                                stream,
                                peer_addr,
                                connection_units,
                                connection_lifecycle,
                            )
                            .await;
                        });
                    }
                    Err(error) => {
                        lifecycle.metrics_handle().record_accept_error();
                        let delay = backoff.failure_delay();
                        warn!(error = %error, ?delay, "Modbus server accept failed");
                        let _ = backoff_interrupted(delay, &mut shutdown_rx).await;
                    }
                }
            }
        }
    };

    // Closing the listen socket precedes every connection-drain wait.
    drop(listener);
    drain_connections(&mut connections, deadline).await
}

pub(crate) async fn drain_connections(
    connections: &mut JoinSet<()>,
    deadline: Instant,
) -> ShutdownOutcome {
    while !connections.is_empty() {
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(deadline) => {
                warn!(remaining = connections.len(), "Modbus server shutdown deadline elapsed");
                connections.abort_all();
                while let Some(result) = connections.join_next().await {
                    report_connection_result(result);
                }
                return ShutdownOutcome::Forced;
            }
            joined = connections.join_next() => {
                if let Some(result) = joined {
                    report_connection_result(result);
                }
            }
        }
    }
    ShutdownOutcome::Drained
}

pub(crate) fn report_connection_result(result: Result<(), JoinError>) {
    if let Err(error) = result
        && !error.is_cancelled()
    {
        warn!(%error, "Modbus server connection task failed");
    }
}

pub(crate) async fn handle_connection<
    S: AsyncStore,
    T: TransportSink + Send,
    R: TransportStream + Send,
>(
    mut sink: T,
    mut stream: R,
    peer_addr: SocketAddr,
    units: Arc<Units<S>>,
    lifecycle: Arc<ServerLifecycle>,
) {
    let mut shutdown_rx = lifecycle.shutdown_receiver();
    let mut answer = BytesMut::new();
    loop {
        if lifecycle.shutdown_deadline().is_some() {
            break;
        }

        let frame = tokio::select! {
            biased;
            _ = shutdown_rx.changed() => None,
            result = stream.recv() => match result {
                Ok(frame) => Some(frame),
                Err(error) => {
                    trace!(peer_addr = %peer_addr, error = %error, "Modbus server receive ended");
                    None
                }
            },
        };
        let Some(frame) = frame else {
            break;
        };

        // Rechecking under the lifecycle lock closes the recv/watch race.
        let Some(_request_guard) = lifecycle.admit_request() else {
            break;
        };

        let unit_id = UnitId(frame.unit_id());
        trace!(
            peer_addr = %peer_addr,
            unit_id = unit_id.0,
            pdu_len = frame.pdu.len(),
            "received Modbus server request"
        );
        // The space of an answer that has been sent is used again.
        answer.resize(MAX_PDU_SIZE, 0);
        let space = answer.first_chunk_mut().expect("the length was just set");
        let Some(reply) = respond(&units, unit_id, &frame.pdu, space).await else {
            debug!(peer_addr = %peer_addr, unit_id = unit_id.0, "no answer to this request");
            continue;
        };
        if let Some(code) = reply.exception {
            debug!(peer_addr = %peer_addr, unit_id = unit_id.0, ?code, "request refused");
        }

        let txn_id = match frame.header {
            FrameHeader::Mbap(header) => header.transaction_id.get(),
            FrameHeader::Rtu { .. } => 0,
        };
        answer.truncate(reply.len);
        let response = response_frame(txn_id, unit_id, answer.split().freeze());
        if let Err(error) = sink.send(response).await {
            debug!(peer_addr = %peer_addr, txn_id, error = %error, "failed to send Modbus response");
            break;
        }
        trace!(peer_addr = %peer_addr, txn_id, "sent Modbus server response");
    }

    // Drop the requests that have arrived but will not run. A socket that closes with
    // unread bytes resets the connection, and that can overtake the last answer. The limit
    // is for all of them together, because a client may never stop sending.
    if let Some(deadline) = lifecycle.shutdown_deadline() {
        let left = deadline.saturating_duration_since(Instant::now());
        let limit = DISCARD_LIMIT.min(left / 2);
        let _ = tokio::time::timeout(limit, async { while stream.recv().await.is_ok() {} }).await;
    }
    debug!(peer_addr = %peer_addr, "Modbus server connection closed");
}

#[derive(Debug)]
pub(crate) struct AcceptBackoff {
    next: Duration,
}

impl AcceptBackoff {
    pub(crate) fn new() -> Self {
        Self {
            next: ACCEPT_BACKOFF_INITIAL,
        }
    }

    pub(crate) fn failure_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(ACCEPT_BACKOFF_MAXIMUM);
        delay
    }

    pub(crate) fn reset(&mut self) {
        self.next = ACCEPT_BACKOFF_INITIAL;
    }
}

pub(crate) async fn backoff_interrupted(
    delay: Duration,
    shutdown_rx: &mut watch::Receiver<Option<Instant>>,
) -> bool {
    if shutdown_rx.borrow().is_some() {
        return true;
    }
    tokio::select! {
        biased;
        changed = shutdown_rx.changed() => changed.is_err() || shutdown_rx.borrow().is_some(),
        () = tokio::time::sleep(delay) => false,
    }
}

/// Runs one request, and writes the answer to the start of `answer`. `None` means that
/// nothing is to be sent.
async fn respond<S: AsyncStore>(
    units: &Units<S>,
    unit_id: UnitId,
    pdu: &[u8],
    answer: &mut [u8; MAX_PDU_SIZE],
) -> Option<Reply> {
    // No request is a broadcast on TCP and TLS, also not one to unit 0.
    let destination = Destination::Unit(unit_id.0);
    let Some(unit) = units.get(unit_id) else {
        return refuse(pdu, destination, units.unserved.exception()?, answer);
    };
    let identification = (&unit.device_id).into();
    serve(
        unit.store.as_ref(),
        pdu,
        destination,
        Some(&identification),
        answer,
    )
    .await
}

fn response_frame(txn_id: u16, unit_id: UnitId, pdu: Bytes) -> Frame {
    let pdu_len = u16::try_from(pdu.len()).expect("MAX_PDU_SIZE fits in u16");
    Frame {
        header: FrameHeader::Mbap(MbapHeader::new(txn_id, unit_id.0, pdu_len)),
        pdu,
    }
}

#[cfg(test)]
mod tests {
    use rusty_modbus_tcp::TransportError;

    use super::*;
    use crate::store::memory::{InMemoryStore, StoreConfig};

    /// A connection on which a request arrives every millisecond, without an end.
    struct Endless;

    impl TransportStream for Endless {
        async fn recv(&mut self) -> Result<Frame, TransportError> {
            tokio::time::sleep(Duration::from_millis(1)).await;
            Ok(response_frame(1, UnitId(1), Bytes::from_static(&[0x07])))
        }
    }

    impl TransportSink for Endless {
        fn send(&mut self, _: Frame) -> impl Future<Output = Result<(), TransportError>> {
            std::future::ready(Ok(()))
        }
    }

    /// The clock of this test stands still until all tasks wait, so the times are exact.
    #[tokio::test(start_paused = true)]
    async fn a_stop_drops_requests_for_10_ms_or_half_of_the_time_that_is_left() {
        for (timeout, limit) in [(60_000, 10), (10, 5)].map(|(timeout, limit)| {
            let ms = Duration::from_millis;
            (ms(timeout), ms(limit))
        }) {
            let listener =
                TcpServerListener::bind("127.0.0.1:0".parse().unwrap(), TcpServerConfig::default())
                    .await
                    .unwrap();
            let lifecycle = ServerLifecycle::new(listener.metrics());
            lifecycle.install_supervisor(tokio::spawn(async { ShutdownOutcome::Drained }));
            lifecycle.shutdown(timeout).await;

            let units = Arc::new(Arc::new(InMemoryStore::new(StoreConfig::default())).into());
            let peer = listener.local_addr().unwrap();
            let start = Instant::now();
            handle_connection(Endless, Endless, peer, units, lifecycle).await;

            // The timer works in whole milliseconds and may round up.
            let took = start.elapsed();
            assert!(took >= limit, "{took:?} for {timeout:?}");
            assert!(
                took <= limit + Duration::from_millis(1),
                "{took:?} for {timeout:?}"
            );
        }
    }

    #[test]
    fn accept_backoff_caps_and_resets() {
        let mut backoff = AcceptBackoff::new();
        let delays: Vec<_> = (0..9).map(|_| backoff.failure_delay()).collect();
        assert_eq!(
            delays,
            [10, 20, 40, 80, 160, 320, 640, 1_000, 1_000].map(Duration::from_millis)
        );

        backoff.reset();
        assert_eq!(backoff.failure_delay(), ACCEPT_BACKOFF_INITIAL);
    }

    #[tokio::test]
    async fn accept_backoff_is_interrupted_by_shutdown() {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(None);
        let wait = tokio::spawn(async move {
            backoff_interrupted(Duration::from_mins(1), &mut shutdown_rx).await
        });
        tokio::task::yield_now().await;

        shutdown_tx.send_replace(Some(Instant::now()));

        assert!(wait.await.unwrap());
    }

    #[tokio::test]
    async fn drain_deadline_wins_over_ready_last_connection() {
        let mut connections = JoinSet::new();
        let (release, released) = tokio::sync::oneshot::channel();
        let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task_completed = Arc::clone(&completed);
        connections.spawn(async move {
            released.await.unwrap();
            task_completed.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        tokio::task::yield_now().await;

        let deadline = Instant::now();
        tokio::time::sleep(Duration::from_millis(1)).await;
        release.send(()).unwrap();
        while !completed.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }

        assert_eq!(
            drain_connections(&mut connections, deadline).await,
            ShutdownOutcome::Forced
        );
        assert!(connections.is_empty());
    }
}
