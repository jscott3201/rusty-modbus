//! `ModbusServer` TCP admission and sequential request execution.

use std::fmt::Display;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rusty_modbus_core::server::{Destination, Reply, refuse};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_tcp::config::TcpServerConfig;
use rusty_modbus_tcp::listener::TcpServerListener;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE, MbapHeader, UnitId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use tracing::{debug, info, trace, warn};

use crate::config::ServerConfig;
use crate::error::{ConnectionRefused, ServerConfigError, ServerError};
use crate::lifecycle::{ServerLifecycle, ServerMetrics, ShutdownOutcome};
use crate::store::AsyncStore;
use crate::units::Units;

const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(10);
const ACCEPT_BACKOFF_MAXIMUM: Duration = Duration::from_secs(1);
/// The longest time that the end of a connection takes when the server stops.
const END_LIMIT_ON_STOP: Duration = Duration::from_millis(10);
/// The longest time that it takes otherwise.
///
/// The end has to wait only if the client has left so many answers unread that the buffers are
/// full. Nobody waits for it then, but the connection still counts against the limit on
/// connections. A second is enough for a client that is only slow, or whose link has to
/// repeat a packet, and is short next to the time that a client may be idle.
const END_LIMIT: Duration = Duration::from_secs(1);
/// What the log has in place of an address for a connection without one.
const NO_ADDRESS: &str = "none";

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
    commands: mpsc::UnboundedSender<Command>,
    active_connections: Arc<AtomicUsize>,
}

/// What the supervisor is asked to do. It owns the tasks of the connections.
enum Command {
    /// Run a connection that did not come from the listener.
    Serve(Pin<Box<dyn Future<Output = ()> + Send>>),
    /// End all connections, and then say so.
    Disconnect(oneshot::Sender<()>),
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
        let active_connections = listener.connection_counter();
        let (commands, received) = mpsc::unbounded_channel();
        let supervisor = tokio::spawn(supervise(
            listener,
            Arc::clone(&units),
            Arc::clone(&lifecycle),
            lifecycle.shutdown_receiver(),
            received,
        ));
        lifecycle.install_supervisor(supervisor);

        Ok(Self {
            config,
            units,
            local_addr,
            lifecycle,
            commands,
            active_connections,
        })
    }

    /// Serves a connection that did not come from the listener, such as one in memory.
    ///
    /// It is one of the server's connections: it counts against
    /// [`ServerConfig::max_connections`] and in [`ServerMetrics::active_connections`], and
    /// [`Self::stop`], [`Self::disconnect_for`] and dropping the server end it as they end
    /// the others. IP access control does not apply to it, and it has only the time limits
    /// of its own `sink` and `stream`. The server calls [`TransportSink::close`] before it
    /// drops them, unless it aborts the connection or an answer could not be sent.
    ///
    /// The frames have to be those of Modbus/TCP. An answer has the transaction identifier
    /// of its request.
    ///
    /// # Errors
    ///
    /// Returns why the server does not take the connection, which is closed then.
    pub fn serve_connection(
        &self,
        sink: impl TransportSink + 'static,
        stream: impl TransportStream + 'static,
    ) -> Result<(), ConnectionRefused> {
        let slot = ConnectionSlot::reserve(&self.active_connections, self.config.max_connections);
        let has_slot = slot.is_some();
        let units = Arc::clone(&self.units);
        let lifecycle = Arc::clone(&self.lifecycle);
        let command = Command::Serve(Box::pin(async move {
            let _slot = slot;
            handle_connection(sink, stream, NO_ADDRESS, units, lifecycle).await;
        }));
        // The command is sent under the lock of the lifecycle, so a stop or a disconnect
        // that comes later also finds this connection.
        let sent = self.lifecycle.admit_connection(|admitted| {
            if !admitted {
                return Err((ConnectionRefused::NotAccepting, command));
            }
            if !has_slot {
                return Err((ConnectionRefused::LimitReached, command));
            }
            self.commands
                .send(command)
                .map_err(|unsent| (ConnectionRefused::NotAccepting, unsent.0))
        });
        // This drops a refused `sink` and `stream`, after the lock.
        sent.map_err(|(refused, _command)| refused)
    }

    /// Ends all connections at once, and refuses new ones for `time`.
    ///
    /// Requests that run are dropped and not answered. When this returns, none of them runs
    /// any more. A task ends only when its store yields, so a store that does not can delay
    /// that.
    ///
    /// Each client sees at once that its connection closes, as when the program in a device
    /// ends. This is not how a device looks that has lost its power or its cable: that one
    /// closes nothing, and its clients wait until their own time limits.
    ///
    /// The server keeps its listen socket, so no other process can take the address in the
    /// meantime. The operating system therefore still completes the handshake of a new TCP
    /// connection. The client's connect succeeds, and the server closes the connection
    /// before it reads a request.
    ///
    /// A second call replaces the time of the first one. If the server has begun to stop,
    /// this does nothing. The connections end also if the caller does not wait.
    pub async fn disconnect_for(&self, time: Duration) {
        let (ended, all_ended) = oneshot::channel();
        // The lifecycle sends the command before a stop can begin. A channel that is just being
        // closed could otherwise keep it, and then nobody would ever answer.
        self.lifecycle.refuse_for(time, || {
            let _ = self.commands.send(Command::Disconnect(ended));
        });
        // An error means that the server stops, which ends them too.
        let _ = all_ended.await;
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

/// Counts a connection that did not come from the listener, until it is dropped.
struct ConnectionSlot(Arc<AtomicUsize>);

impl ConnectionSlot {
    fn reserve(active: &Arc<AtomicUsize>, maximum: usize) -> Option<Self> {
        active
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                (active < maximum).then_some(active + 1)
            })
            .ok()?;
        Some(Self(Arc::clone(active)))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn supervise<S: AsyncStore + 'static>(
    listener: TcpServerListener,
    units: Arc<Units<S>>,
    lifecycle: Arc<ServerLifecycle>,
    mut shutdown_rx: watch::Receiver<Option<Instant>>,
    mut commands: mpsc::UnboundedReceiver<Command>,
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
            Some(command) = commands.recv() => match command {
                Command::Serve(connection) => {
                    connections.spawn(connection);
                }
                Command::Disconnect(ended) => {
                    debug!(connections = connections.len(), "ending all connections");
                    abort_connections(&mut connections).await;
                    let _ = ended.send(());
                }
            },
            result = async {
                backoff.pause().await;
                listener.accept().await
            } => {
                match result {
                    Ok((sink, stream, peer_addr, guard)) => {
                        backoff.reset();
                        // This state read shares the seal lock, so an accepted
                        // socket is either admitted before the seal or dropped.
                        if !lifecycle.admit_connection(|admitted| admitted) {
                            debug!(peer_addr = %peer_addr, "refused Modbus server connection");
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
                        let delay = backoff.failed();
                        warn!(error = %error, ?delay, "Modbus server accept failed");
                    }
                }
            }
        }
    };

    // Closing the listen socket precedes every connection-drain wait.
    drop(listener);
    // Nothing is sent after the stop has begun, so these are the last commands. A disconnect
    // still counts. A connection that no task has started to serve ends here.
    while let Ok(command) = commands.try_recv() {
        if let Command::Disconnect(ended) = command {
            abort_connections(&mut connections).await;
            let _ = ended.send(());
        }
    }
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
                abort_connections(connections).await;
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

/// Aborts all connections, and waits until their tasks have ended.
async fn abort_connections(connections: &mut JoinSet<()>) {
    connections.abort_all();
    while let Some(result) = connections.join_next().await {
        report_connection_result(result);
    }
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
    peer_addr: impl Display + Send + Sync,
    units: Arc<Units<S>>,
    lifecycle: Arc<ServerLifecycle>,
) {
    let mut shutdown_rx = lifecycle.shutdown_receiver();
    let mut answer = BytesMut::new();
    let can_send = loop {
        if lifecycle.shutdown_deadline().is_some() {
            break true;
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
            break true;
        };

        // Rechecking under the lifecycle lock closes the recv/watch race.
        let Some(_request_guard) = lifecycle.admit_request() else {
            break true;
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
            break false;
        }
        trace!(peer_addr = %peer_addr, txn_id, "sent Modbus server response");
    };

    let sink = can_send.then_some(&mut sink);
    end_connection(sink, &mut stream, &peer_addr, &lifecycle, &mut shutdown_rx).await;
    debug!(peer_addr = %peer_addr, "Modbus server connection closed");
}

/// Tells the client that no more answers come, if there is a `sink` that still works.
///
/// When the server stops, this then drops the requests that have arrived but will not run. A
/// socket that closes with unread bytes resets the connection, and that can overtake the last
/// answer. One limit is for all of this together, because a client may never read, or never
/// stop sending.
async fn end_connection(
    sink: Option<&mut impl TransportSink>,
    stream: &mut impl TransportStream,
    peer_addr: &(impl Display + Sync),
    lifecycle: &ServerLifecycle,
    shutdown_rx: &mut watch::Receiver<Option<Instant>>,
) {
    let mut close = pin!(async {
        if let Some(sink) = sink
            && let Err(error) = sink.close().await
        {
            debug!(peer_addr = %peer_addr, error = %error, "failed to end the connection in order");
        }
    });
    if lifecycle.shutdown_deadline().is_none() {
        tokio::select! {
            biased;
            // The stop goes on with `close`, but gives it less time.
            _ = shutdown_rx.changed() => {}
            _ = tokio::time::timeout(END_LIMIT, &mut close) => return,
        }
    }
    if let Some(deadline) = lifecycle.shutdown_deadline() {
        let left = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(END_LIMIT_ON_STOP.min(left / 2), async {
            close.await;
            while stream.recv().await.is_ok() {}
        })
        .await;
    }
}

/// The pause before the next accept, which gets longer with each error in a row.
///
/// It is a part of the accept, so whatever else a supervisor waits for goes on.
#[derive(Debug)]
pub(crate) struct AcceptBackoff {
    next: Duration,
    paused_until: Option<Instant>,
}

impl AcceptBackoff {
    pub(crate) fn new() -> Self {
        Self {
            next: ACCEPT_BACKOFF_INITIAL,
            paused_until: None,
        }
    }

    /// Begins a pause after an error, and returns how long it is.
    pub(crate) fn failed(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(ACCEPT_BACKOFF_MAXIMUM);
        self.paused_until = Some(Instant::now() + delay);
        delay
    }

    /// Waits until the pause is over. A call that was dropped can be made again.
    pub(crate) async fn pause(&self) {
        if let Some(until) = self.paused_until {
            tokio::time::sleep_until(until).await;
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new();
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
    let reply = unit
        .store
        .respond(pdu, destination, Some(&identification), answer)
        .await?;
    if (1..=MAX_PDU_SIZE).contains(&reply.len) {
        Some(reply)
    } else {
        warn!(
            unit_id = unit_id.0,
            len = reply.len,
            "a store gave an answer of a wrong length"
        );
        refuse(pdu, destination, ExceptionCode::ServerDeviceFailure, answer)
    }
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

    /// A connection on which a request arrives every millisecond, without an end. To end its
    /// own side takes this long.
    #[derive(Clone, Copy)]
    struct Endless(Duration);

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

        async fn close(&mut self) -> Result<(), TransportError> {
            tokio::time::sleep(self.0).await;
            Ok(())
        }
    }

    /// The clock of this test stands still until all tasks wait, so the times are exact.
    #[tokio::test(start_paused = true)]
    async fn a_stop_gives_an_end_10_ms_or_half_of_the_time_that_is_left() {
        for (timeout, limit, close) in [
            (60_000, 10, 0),
            (60_000, 10, 4),
            (60_000, 10, 60_000),
            (10, 5, 0),
            (10, 5, 4),
            (10, 5, 60_000),
        ]
        .map(|(timeout, limit, close)| {
            let ms = Duration::from_millis;
            (ms(timeout), ms(limit), ms(close))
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
            let connection = Endless(close);
            handle_connection(connection, connection, peer, units, lifecycle).await;

            // The timer works in whole milliseconds and may round up.
            let took = start.elapsed();
            assert!(took >= limit, "{took:?} for {timeout:?}, {close:?}");
            assert!(
                took <= limit + Duration::from_millis(1),
                "{took:?} for {timeout:?}, {close:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn accept_backoff_caps_and_resets() {
        let mut backoff = AcceptBackoff::new();
        for delay in [10, 20, 40, 80, 160, 320, 640, 1_000, 1_000].map(Duration::from_millis) {
            assert_eq!(backoff.failed(), delay);
            let begin = Instant::now();
            // A pause that is interrupted ends when it would have ended anyway.
            let _ = tokio::time::timeout(delay / 2, backoff.pause()).await;
            assert_eq!(begin.elapsed(), delay / 2);
            backoff.pause().await;
            assert_eq!(begin.elapsed(), delay);
            backoff.pause().await;
            assert_eq!(begin.elapsed(), delay);
        }

        backoff.failed();
        backoff.reset();
        let begin = Instant::now();
        backoff.pause().await;
        assert_eq!(begin.elapsed(), Duration::ZERO);
        assert_eq!(backoff.failed(), ACCEPT_BACKOFF_INITIAL);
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
