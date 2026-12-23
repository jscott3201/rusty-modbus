//! `ModbusClient`, the asynchronous Modbus client.

use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use rusty_modbus_core::client::tcp::UnitZero;
use rusty_modbus_core::client::{Request, rtu};
use rusty_modbus_rtu::RtuConfig;
use rusty_modbus_tcp::{TcpConfig, TcpTransport};
use rusty_modbus_types::{MAX_RTU_ADU_SIZE, UnitId};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::config::{ClientConfig, RequestOptions};
use crate::error::ClientError;
use crate::host::{self, Connection, Host, Port};
use crate::protocol::{Protocol, core_time};
use crate::session::{SessionRetirementReason, SessionReuseVerdict};

/// An asynchronous Modbus client for one connection.
///
/// The same type serves Modbus/TCP with or without TLS, a serial line, and RTU over TCP.
///
/// | Connection | Constructor |
/// |---|---|
/// | Modbus/TCP | [`connect`](Self::connect) |
/// | Modbus/TCP over TLS, or over any other stream | [`from_stream`](Self::from_stream) |
/// | A serial port | [`from_serial_port`](Self::from_serial_port) |
/// | RTU over TCP | [`connect_rtu_over_tcp`](Self::connect_rtu_over_tcp) |
/// | RTU over any other stream | [`from_rtu_stream`](Self::from_rtu_stream) |
///
/// The value is a handle. A clone, or the result of [`with`](Self::with), is another handle to
/// the same connection, and costs little.
///
/// A request that is dropped before its result is cancelled. A frame that is being sent then
/// still goes out to its end, because the peer would take what follows for the rest of it.
///
/// [`shutdown`](Self::shutdown) lets the requests on their way finish.
/// [`abort`](Self::abort) ends them at once, and so does dropping the last handle.
#[derive(Clone)]
pub struct ModbusClient {
    owner: Arc<Owner>,
    options: RequestOptions,
}

/// What all handles share. If it is dropped, the client ends.
struct Owner {
    host: Arc<Host>,
    config: ClientConfig,
    /// Whether unit 0 is a broadcast. If not, a device answers it.
    has_broadcasts: bool,
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.host.abort(SessionRetirementReason::FinalOwnerDropped);
    }
}

impl ModbusClient {
    /// Connects to a Modbus/TCP server, within [`ClientConfig::timeout`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Connect`] if that fails.
    pub async fn connect(addr: SocketAddr, config: ClientConfig) -> Result<Self, ClientError> {
        let stream = TcpTransport::connect_stream(&tcp_config(&config), addr).await?;
        Ok(Self::from_stream(stream, config))
    }

    /// Makes a client for Modbus/TCP on a connection that is open, such as one with TLS.
    ///
    /// The client resets the connection if it closes while a write has no answer, so that the
    /// operating system does not send the write later. It can do that on a
    /// [`TcpStream`](tokio::net::TcpStream) and on a boxed
    /// [`OverTcp`](rusty_modbus_tcp::OverTcp), and not on any other stream.
    ///
    /// # Panics
    ///
    /// Panics if there is no Tokio runtime, because the client has a task.
    #[must_use]
    pub fn from_stream<T>(stream: T, config: ClientConfig) -> Self
    where
        T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let has_broadcasts = config.unit_zero == UnitZero::Broadcast;
        let protocol = Protocol::tcp(&config);
        Self::new(Box::new(stream), None, protocol, has_broadcasts, config)
    }

    /// Connects to a device or a gateway that speaks RTU over TCP, within
    /// [`ClientConfig::timeout`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Connect`] if that fails.
    pub async fn connect_rtu_over_tcp(
        addr: SocketAddr,
        config: ClientConfig,
    ) -> Result<Self, ClientError> {
        let stream = TcpTransport::connect_stream(&tcp_config(&config), addr).await?;
        Ok(Self::from_rtu_stream(stream, config))
    }

    /// Makes a client for RTU on a connection that is open and delivers bytes at once, such as
    /// one of TCP.
    ///
    /// One request is on its way at a time, because RTU has no request number. For the same
    /// reason a fault closes the connection: no answer in time, a damaged frame, an answer that
    /// does not fit, or bytes that no request has asked for. So does a request that follows one
    /// whose caller gave up, unless the answer to that one has come.
    ///
    /// # Panics
    ///
    /// Panics if there is no Tokio runtime, because the client has a task.
    #[must_use]
    pub fn from_rtu_stream<T>(stream: T, config: ClientConfig) -> Self
    where
        T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let timeout = core_time(config.timeout);
        let mut settings = rtu::Config::over_tcp(timeout);
        settings.send_timeout = config.send_timeout.map_or(timeout, core_time);
        let protocol = Protocol::rtu(settings, &config);
        Self::new(Box::new(stream), None, protocol, true, config)
    }

    /// Makes a client for RTU on a serial port, such as one that `SerialTransport::open` of
    /// `rusty-modbus-rtu` has opened.
    ///
    /// `line` has the speed of the port and its times. The answer has
    /// [`RtuConfig::response_timeout`], and not [`ClientConfig::timeout`].
    ///
    /// One request is on the line at a time. After a fault, the next one waits until the line
    /// has been silent for [`RtuConfig::quiet_time`], and the client goes on.
    ///
    /// # Panics
    ///
    /// Panics if there is no Tokio runtime, because the client has a task.
    #[must_use]
    pub fn from_serial_port<T>(stream: T, line: &RtuConfig, config: ClientConfig) -> Self
    where
        T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let line = line.resolve();
        let port = Port::new(line.character_time(), line.quiet_time());
        let mut settings = rtu::Config::serial(line.timing(), core_time(line.response_timeout()));
        settings.line = rtu::Line::Serial {
            silence: line.timing().t3_5(),
            quiet: core_time(line.quiet_time()),
            turnaround: core_time(line.turnaround_time()),
        };
        // The port takes the bytes quickly, but sending ends when they have left.
        let leaving = port.time_for(MAX_RTU_ADU_SIZE);
        let send_timeout = config.send_timeout.unwrap_or(config.timeout);
        settings.send_timeout = core_time(send_timeout.saturating_add(leaving));
        let protocol = Protocol::rtu(settings, &config);
        Self::new(Box::new(stream), Some(port), protocol, true, config)
    }

    fn new(
        connection: Box<dyn Connection>,
        port: Option<Port>,
        protocol: Protocol,
        has_broadcasts: bool,
        config: ClientConfig,
    ) -> Self {
        debug!(?config, "starting a Modbus client");
        let has_retries = config.retry.max_retries > 0;
        let host = Host::new(connection, port, protocol, has_retries);
        let task = tokio::spawn(host::run(Arc::clone(&host)));
        Self {
            owner: Arc::new(Owner {
                host,
                config,
                has_broadcasts,
                task: tokio::sync::Mutex::new(Some(task)),
            }),
            options: RequestOptions::new(),
        }
    }

    /// Returns a handle whose requests have these options. It replaces those of this handle.
    ///
    /// ```no_run
    /// # async fn example(client: rusty_modbus_client::ModbusClient)
    /// # -> Result<(), rusty_modbus_client::ClientError> {
    /// use std::time::Duration;
    /// use rusty_modbus_client::RequestOptions;
    ///
    /// // This device needs up to 20 s for its answer.
    /// let slow = client.with(RequestOptions::new().timeout(Duration::from_secs(20)));
    /// let values = slow.read_holding_registers(client.unit_id(), 0, 10).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with(&self, options: RequestOptions) -> Self {
        Self {
            owner: Arc::clone(&self.owner),
            options,
        }
    }

    /// Whether requests can still go out.
    ///
    /// This is what the client has seen of the connection. It does not ask the peer, so a peer
    /// that vanished without a word can count as connected until TCP notices.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.owner.host.is_connected()
    }

    /// The unit in the configuration. The client itself does not use it.
    #[must_use]
    pub fn unit_id(&self) -> UnitId {
        self.owner.config.unit_id
    }

    /// Whether the connection could be used again after this client.
    ///
    /// This is [`SessionReuseVerdict::ReuseEligible`] only after a [`shutdown`](Self::shutdown)
    /// in which every request was done and nothing was in doubt. The first reason against it
    /// stays.
    #[must_use]
    pub fn session_reuse_verdict(&self) -> SessionReuseVerdict {
        self.owner.host.verdict()
    }

    /// Notes what a method found out about an answer that the core let through.
    pub(crate) fn retire(&self, reason: SessionRetirementReason) {
        self.owner.host.retire(reason);
    }

    /// Whether requests to unit 0 get no answer.
    pub(crate) fn is_broadcast(&self, unit_id: UnitId) -> bool {
        unit_id.is_broadcast() && self.owner.has_broadcasts
    }

    /// Sends a request PDU, and returns the PDU of the answer.
    ///
    /// This is for custom functions, and for programs that pass requests on. Every typed method
    /// uses it. The answer comes from the right unit, has the function code of the request, and
    /// fits what the request asks for, as far as the function is known. It is empty if no answer
    /// is due, as after a broadcast.
    ///
    /// On RTU, a custom function needs [`RequestOptions::answer_length`]. A custom function is
    /// sent again only after exception 0x06, unless [`RequestOptions::repeat`] says that it
    /// changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if the
    /// answer is an exception.
    pub async fn request(&self, unit_id: UnitId, pdu: &[u8]) -> Result<Bytes, ClientError> {
        let mut request = Request::new(unit_id.0, pdu);
        request.answer_timeout = self.options.timeout.map(core_time);
        request.repeat = self.options.repeat;
        request.answer_length = self.options.answer_length;
        request.accept_unused_bits = self.options.accept_unused_bits;
        self.owner.host.exchange(request).await
    }

    /// Lets the requests on their way finish, and closes the connection.
    ///
    /// New requests fail with [`ClientError::NotConnected`], and those that still wait for one
    /// of the [`max_in_flight`](ClientConfig::max_in_flight) places with
    /// [`ClientError::ShuttingDown`]. The others have [`ClientConfig::shutdown_timeout`] from
    /// the first call, and end with [`ClientError::ShuttingDown`] after that.
    ///
    /// The stream ends in order, which over TLS sends `close_notify`. It does not if a write has
    /// no answer, because the write could still leave with that.
    ///
    /// When this returns, the task of the client has ended. If the future is dropped, the
    /// shutdown goes on and still closes the connection, and another call waits for it.
    pub async fn shutdown(&self) {
        self.end().await;
    }

    /// Like [`shutdown`](Self::shutdown), but returns the connection if it can be used again.
    ///
    /// That is the case if [`session_reuse_verdict`](Self::session_reuse_verdict) is
    /// [`SessionReuseVerdict::ReuseEligible`], if an earlier [`shutdown`](Self::shutdown) has not
    /// closed the connection or begun to end it, if no other call has taken it, and if it is a
    /// `T`. If the future is dropped, the connection closes, over TLS without `close_notify`.
    pub async fn shutdown_and_take<T: 'static>(&self) -> Option<T> {
        let taker = self.owner.host.taker();
        self.end().await;
        let connection: Box<dyn std::any::Any> = taker.take()?;
        connection.downcast().ok().map(|connection| *connection)
    }

    /// Lets the client end, and waits for that.
    async fn end(&self) {
        let host = &self.owner.host;
        host.seal(self.owner.config.shutdown_timeout);
        let mut task = self.owner.task.lock().await;
        if let Some(handle) = task.as_mut() {
            let result = handle.await;
            *task = None;
            if result.is_err() {
                host.retire(SessionRetirementReason::BackgroundTaskFailed);
            }
        }
    }

    /// Ends every request with [`ClientError::ShuttingDown`], and drops the connection.
    ///
    /// This does not wait, and needs no Tokio runtime. A frame that is being sent stops where
    /// it is. [`shutdown`](Self::shutdown) can be called afterwards to wait for the end of the
    /// task.
    pub fn abort(&self) {
        self.owner.host.abort(SessionRetirementReason::Aborted);
    }
}

fn tcp_config(config: &ClientConfig) -> TcpConfig {
    TcpConfig {
        connect_timeout: config.timeout,
        ..TcpConfig::default()
    }
}

impl std::fmt::Debug for ModbusClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModbusClient")
            .field("unit_id", &self.unit_id())
            .field("connected", &self.is_connected())
            .field("active", &self.owner.host.active())
            .field("session_reuse_verdict", &self.session_reuse_verdict())
            .finish_non_exhaustive()
    }
}
