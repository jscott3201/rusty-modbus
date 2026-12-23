//! TLS client and server transport halves.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use rustls::pki_types::ServerName;
use rusty_modbus_frame::error::FrameError;
use rusty_modbus_frame::frame::Frame;
use rusty_modbus_frame::mbap::MbapCodec;
use rusty_modbus_tcp::OverTcp;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_util::codec::Framed;
use tracing::{debug, trace, warn};

use crate::config::TlsClientConfig;
use crate::error::TlsError;
use crate::tls_config;

/// TLS client transport — connects to a Modbus/TCP Security server.
pub struct TlsTransport;

impl TlsTransport {
    /// Connect to a Modbus/TCP Security server with mutual TLS authentication.
    ///
    /// Enforces TLS 1.3 with mutual x.509v3 authentication.
    ///
    /// # Errors
    ///
    /// Returns [`TlsError::Timeout`] after `config.connect_timeout`, or another [`TlsError`] on
    /// handshake failure, certificate issues, or I/O errors.
    pub async fn connect(
        addr: SocketAddr,
        config: &TlsClientConfig,
    ) -> Result<(TlsSink, TlsRecvStream), TlsError> {
        let stream = Self::connect_stream(addr, config).await?;
        let (sink, stream) = Framed::new(stream, MbapCodec).split();
        Ok((
            TlsSink::new(sink, config.write_timeout),
            TlsRecvStream::new(stream, config.read_timeout),
        ))
    }

    /// Like [`connect`](Self::connect), but puts no frames on the connection. The client of
    /// `rusty-modbus-client` takes the result as it is.
    ///
    /// The read and write timeouts of `config` are not used.
    ///
    /// # Errors
    ///
    /// Returns [`TlsError::Timeout`] after `config.connect_timeout`, or another [`TlsError`] on
    /// handshake failure, certificate issues, or I/O errors.
    #[tracing::instrument(level = "debug", skip(config), fields(addr = %addr, server_name = ?config.server_name))]
    pub async fn connect_stream(
        addr: SocketAddr,
        config: &TlsClientConfig,
    ) -> Result<Box<dyn OverTcp>, TlsError> {
        debug!("building TLS client configuration");
        let rustls_config = tls_config::build_client_config(config)?;
        let connector = TlsConnector::from(Arc::new(rustls_config));

        // Verify the server certificate against the configured hostname (SNI +
        // DNS-SAN check) when set, otherwise against the connection IP address.
        let server_name = match &config.server_name {
            Some(name) => ServerName::try_from(name.clone())
                .map_err(|_| TlsError::Certificate(format!("invalid server name: {name}")))?,
            None => ServerName::IpAddress(addr.ip().into()),
        };
        let connect = async {
            debug!(connect_timeout = ?config.connect_timeout, "connecting TLS TCP socket");
            let tcp_stream = TcpStream::connect(addr).await?;
            tcp_stream.set_nodelay(true)?;
            debug!("starting TLS handshake");
            let tls_stream = connector.connect(server_name, tcp_stream).await;
            tls_stream.map_err(|e| TlsError::Handshake(e.to_string()))
        };
        let tls_stream = timeout(config.connect_timeout, connect)
            .await
            .map_err(|_| TlsError::Timeout)??;
        debug!("TLS client handshake complete");
        Ok(Box::new(ClientStream(tls_stream)))
    }
}

/// The client's end of a TLS connection.
struct ClientStream(TlsStream<TcpStream>);

impl OverTcp for ClientStream {
    fn socket(&self) -> &TcpStream {
        self.0.get_ref().0
    }
}

impl AsyncRead for ClientStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, output)
    }
}

impl AsyncWrite for ClientStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Write half of a TLS transport (works for both client and server sides).
pub struct TlsSink {
    inner: Box<dyn Sink<Frame, Error = FrameError> + Send + Unpin>,
    write_timeout: Option<Duration>,
}

impl TlsSink {
    /// Create from any `Sink<Frame>` implementor.
    pub(crate) fn new<S>(sink: S, write_timeout: Option<Duration>) -> Self
    where
        S: Sink<Frame, Error = FrameError> + Send + Unpin + 'static,
    {
        Self {
            inner: Box::new(sink),
            write_timeout,
        }
    }
}

impl rusty_modbus_tcp::TransportSink for TlsSink {
    async fn send(&mut self, frame: Frame) -> Result<(), rusty_modbus_tcp::TransportError> {
        let unit_id = frame.unit_id();
        let pdu_len = frame.pdu.len();
        trace!(unit_id, pdu_len, "sending TLS Modbus frame");
        let fut = SinkExt::send(&mut self.inner, frame);
        let result = if let Some(dur) = self.write_timeout {
            match timeout(dur, fut).await {
                Ok(result) => result.map_err(rusty_modbus_tcp::TransportError::Frame),
                Err(_) => Err(rusty_modbus_tcp::TransportError::Timeout),
            }
        } else {
            fut.await.map_err(rusty_modbus_tcp::TransportError::Frame)
        };
        if let Err(error) = &result {
            warn!(unit_id, pdu_len, error = %error, "failed to send TLS Modbus frame");
        }
        result
    }

    /// Sends `close_notify`, and ends the stream to the peer. The write timeout applies.
    async fn close(&mut self) -> Result<(), rusty_modbus_tcp::TransportError> {
        let fut = SinkExt::close(&mut self.inner);
        let result = match self.write_timeout {
            Some(dur) => timeout(dur, fut)
                .await
                .map_err(|_| rusty_modbus_tcp::TransportError::Timeout)?,
            None => fut.await,
        };
        result.map_err(rusty_modbus_tcp::TransportError::Frame)
    }
}

/// Read half of a TLS transport (works for both client and server sides).
pub struct TlsRecvStream {
    inner: Box<dyn Stream<Item = Result<Frame, FrameError>> + Send + Unpin>,
    read_timeout: Option<Duration>,
}

impl TlsRecvStream {
    /// Create from any `Stream<Item = Result<Frame, FrameError>>` implementor.
    pub(crate) fn new<S>(stream: S, read_timeout: Option<Duration>) -> Self
    where
        S: Stream<Item = Result<Frame, FrameError>> + Send + Unpin + 'static,
    {
        Self {
            inner: Box::new(stream),
            read_timeout,
        }
    }
}

impl rusty_modbus_tcp::TransportStream for TlsRecvStream {
    async fn recv(&mut self) -> Result<Frame, rusty_modbus_tcp::TransportError> {
        let fut = self.inner.next();
        let item = if let Some(dur) = self.read_timeout {
            if let Ok(item) = timeout(dur, fut).await {
                item
            } else {
                trace!(timeout = ?dur, "timed out waiting for TLS Modbus frame");
                return Err(rusty_modbus_tcp::TransportError::Timeout);
            }
        } else {
            fut.await
        };

        match item {
            Some(Ok(frame)) => {
                trace!(
                    unit_id = frame.unit_id(),
                    pdu_len = frame.pdu.len(),
                    "received TLS Modbus frame"
                );
                Ok(frame)
            }
            Some(Err(e)) => {
                warn!(error = %e, "failed to decode TLS Modbus frame");
                Err(rusty_modbus_tcp::TransportError::Frame(e))
            }
            None => {
                debug!("TLS Modbus stream disconnected");
                Err(rusty_modbus_tcp::TransportError::Disconnected)
            }
        }
    }
}
