//! TCP client connection establishment.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_frame::frame::Frame;
use rusty_modbus_frame::mbap::MbapCodec;
use tokio::io::ReadBuf;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_util::codec::Framed;
use tracing::{debug, trace, warn};

use crate::config::TcpConfig;
use crate::error::TransportError;
use crate::transport::{TransportConnect, TransportSink, TransportStream};

/// Interval between TCP keepalive probes once the idle `keepalive` time
/// elapses. Bounds dead-peer detection latency instead of inheriting the long
/// OS default probe interval.
const KEEPALIVE_PROBE_INTERVAL: Duration = Duration::from_secs(10);

/// TCP client transport — connects to a Modbus/TCP server.
pub struct TcpTransport;

impl TransportConnect for TcpTransport {
    type Sink = TcpSink;
    type Stream = TcpRecvStream;

    async fn connect(
        config: TcpConfig,
        addr: SocketAddr,
    ) -> Result<(Self::Sink, Self::Stream), TransportError> {
        let stream = Self::connect_stream(&config, addr).await?;
        Ok(Self::split(stream, &config))
    }
}

impl TcpTransport {
    /// Connects and sets the options of the socket, but puts no frames on it.
    ///
    /// The read and write timeouts of `config` are not used. They are for the two halves that
    /// [`split`](Self::split) returns.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Timeout`] after `config.connect_timeout`, or
    /// [`TransportError::Io`] if there is no connection or the socket refuses an option.
    pub async fn connect_stream(
        config: &TcpConfig,
        addr: SocketAddr,
    ) -> Result<TcpStream, TransportError> {
        debug!(
            addr = %addr,
            connect_timeout = ?config.connect_timeout,
            "connecting TCP transport"
        );
        let stream = timeout(config.connect_timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| TransportError::Timeout)?
            .map_err(TransportError::Io)?;

        configure_socket(&stream, config)?;
        debug!(addr = %addr, "TCP transport connected");
        Ok(stream)
    }

    /// Makes the two halves of a transport from a connection. They have the read and write
    /// timeouts of `config`.
    #[must_use]
    pub fn split(stream: TcpStream, config: &TcpConfig) -> (TcpSink, TcpRecvStream) {
        let (sink, stream) = Framed::new(stream, MbapCodec).split();
        (
            TcpSink::new(sink, config.write_timeout),
            TcpRecvStream::new(stream, config.read_timeout),
        )
    }

    /// Puts two halves together again.
    ///
    /// Returns nothing if they are not of the same connection, or if they hold bytes that were
    /// received but not used, or not sent. Without these bytes the connection would be out of
    /// step, so it closes.
    #[must_use]
    pub fn unsplit(sink: TcpSink, stream: TcpRecvStream) -> Option<TcpStream> {
        let parts = sink.inner.reunite(stream.inner).ok()?.into_parts();
        (parts.read_buf.is_empty() && parts.write_buf.is_empty()).then_some(parts.io)
    }
}

/// Apply TCP socket options per Modbus TCP Guide §4.2–4.3.
fn configure_socket(stream: &TcpStream, config: &TcpConfig) -> Result<(), TransportError> {
    stream.set_nodelay(config.tcp_nodelay)?;
    trace!(tcp_nodelay = config.tcp_nodelay, "configured TCP nodelay");

    let sock_ref = socket2::SockRef::from(stream);
    if let Some(keepalive_duration) = config.keepalive {
        // Set an explicit probe interval as well as the idle time so that
        // dead-peer detection has a bounded, predictable upper bound rather
        // than relying on the (long) OS default probe interval. The reader no
        // longer tears down idle connections on read-timeout, so keepalive is
        // the mechanism that eventually surfaces a silently half-open socket.
        let keepalive = socket2::TcpKeepalive::new()
            .with_time(keepalive_duration)
            .with_interval(KEEPALIVE_PROBE_INTERVAL);
        sock_ref.set_tcp_keepalive(&keepalive)?;
        trace!(
            keepalive = ?keepalive_duration,
            interval = ?KEEPALIVE_PROBE_INTERVAL,
            "configured TCP keepalive"
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Split halves
// ---------------------------------------------------------------------------

type InnerSink = SplitSink<Framed<TcpStream, MbapCodec>, Frame>;
type InnerStream = SplitStream<Framed<TcpStream, MbapCodec>>;

/// What a look at an idle TCP connection has shown.
///
/// [`Self::NoAdverseSignal`] does not say that the peer is there, or that nothing will come
/// after the look.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpIdleObservation {
    /// Nothing speaks against the connection.
    NoAdverseSignal,
    /// There is something to read, although nothing was asked for.
    QueuedInput,
    /// The peer has closed the connection.
    PeerClosed,
    /// The socket reports an error of this kind.
    SocketError(ErrorKind),
}

/// Looks at an idle TCP connection, without waiting for anything.
///
/// This sends nothing and takes nothing out of the socket.
#[must_use]
pub fn inspect_idle_tcp(stream: &TcpStream) -> TcpIdleObservation {
    let mut byte = [0_u8; 1];
    let mut buffer = ReadBuf::new(&mut byte);
    let mut context = Context::from_waker(Waker::noop());
    classify_peek(stream.poll_peek(&mut context, &mut buffer))
}

fn classify_peek(result: Poll<std::io::Result<usize>>) -> TcpIdleObservation {
    match result {
        Poll::Pending => TcpIdleObservation::NoAdverseSignal,
        Poll::Ready(Ok(0)) => TcpIdleObservation::PeerClosed,
        Poll::Ready(Ok(_)) => TcpIdleObservation::QueuedInput,
        Poll::Ready(Err(error)) => TcpIdleObservation::SocketError(error.kind()),
    }
}

/// Write half of a TCP transport.
pub struct TcpSink {
    inner: InnerSink,
    write_timeout: Option<Duration>,
}

impl TcpSink {
    /// Create from a framed sink half.
    pub(crate) fn new(sink: InnerSink, write_timeout: Option<Duration>) -> Self {
        Self {
            inner: sink,
            write_timeout,
        }
    }
}

impl TransportSink for TcpSink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        let unit_id = frame.unit_id();
        let pdu_len = frame.pdu.len();
        trace!(unit_id, pdu_len, "sending TCP Modbus frame");
        let fut = SinkExt::send(&mut self.inner, frame);
        let result = if let Some(dur) = self.write_timeout {
            match timeout(dur, fut).await {
                Ok(result) => result.map_err(TransportError::Frame),
                Err(_) => Err(TransportError::Timeout),
            }
        } else {
            fut.await.map_err(TransportError::Frame)
        };
        if let Err(error) = &result {
            warn!(unit_id, pdu_len, error = %error, "failed to send TCP Modbus frame");
        }
        result
    }

    /// Ends the stream to the peer. The write timeout applies.
    async fn close(&mut self) -> Result<(), TransportError> {
        let fut = SinkExt::close(&mut self.inner);
        let result = match self.write_timeout {
            Some(dur) => timeout(dur, fut)
                .await
                .map_err(|_| TransportError::Timeout)?,
            None => fut.await,
        };
        result.map_err(TransportError::Frame)
    }
}

/// Read half of a TCP transport.
pub struct TcpRecvStream {
    inner: InnerStream,
    read_timeout: Option<Duration>,
}

impl TcpRecvStream {
    /// Create from a framed stream half.
    pub(crate) fn new(stream: InnerStream, read_timeout: Option<Duration>) -> Self {
        Self {
            inner: stream,
            read_timeout,
        }
    }
}

impl TransportStream for TcpRecvStream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        let fut = self.inner.next();
        let item = if let Some(dur) = self.read_timeout {
            if let Ok(item) = timeout(dur, fut).await {
                item
            } else {
                trace!(timeout = ?dur, "timed out waiting for TCP Modbus frame");
                return Err(TransportError::Timeout);
            }
        } else {
            fut.await
        };

        match item {
            Some(Ok(frame)) => {
                trace!(
                    unit_id = frame.unit_id(),
                    pdu_len = frame.pdu.len(),
                    "received TCP Modbus frame"
                );
                Ok(frame)
            }
            Some(Err(e)) => {
                warn!(error = %e, "failed to decode TCP Modbus frame");
                Err(TransportError::Frame(e))
            }
            None => {
                debug!("TCP Modbus stream disconnected");
                Err(TransportError::Disconnected)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    async fn connected_pair() -> (TcpStream, TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = TcpConfig::default();
        let (client, accepted) = tokio::join!(
            TcpTransport::connect_stream(&config, addr),
            listener.accept()
        );
        (client.unwrap(), accepted.unwrap().0)
    }

    async fn wait_for_observation(stream: &TcpStream, expected: TcpIdleObservation) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while inspect_idle_tcp(stream) != expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("socket state should become immediately observable");
    }

    #[tokio::test]
    async fn a_clean_connection_has_no_adverse_signal() {
        let (stream, _peer) = connected_pair().await;

        assert_eq!(
            inspect_idle_tcp(&stream),
            TcpIdleObservation::NoAdverseSignal
        );
        assert_eq!(
            inspect_idle_tcp(&stream),
            TcpIdleObservation::NoAdverseSignal
        );
    }

    #[tokio::test]
    async fn queued_input_is_reported_without_consuming_it() {
        let (mut stream, mut peer) = connected_pair().await;
        peer.write_all(&[0x12, 0x34, 0x00]).await.unwrap();

        wait_for_observation(&stream, TcpIdleObservation::QueuedInput).await;
        assert_eq!(inspect_idle_tcp(&stream), TcpIdleObservation::QueuedInput);

        let mut received = [0; 3];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, [0x12, 0x34, 0x00]);
        assert_eq!(
            inspect_idle_tcp(&stream),
            TcpIdleObservation::NoAdverseSignal
        );
    }

    #[tokio::test]
    async fn peer_eof_is_reported_without_consuming() {
        let (stream, peer) = connected_pair().await;
        drop(peer);

        wait_for_observation(&stream, TcpIdleObservation::PeerClosed).await;
        assert_eq!(inspect_idle_tcp(&stream), TcpIdleObservation::PeerClosed);
    }

    #[tokio::test]
    async fn halves_can_be_put_together_unless_bytes_would_be_lost() {
        let config = TcpConfig {
            read_timeout: Some(Duration::from_millis(20)),
            ..TcpConfig::default()
        };
        let (stream, mut peer) = connected_pair().await;
        let address = stream.local_addr().unwrap();

        let (sink, stream) = TcpTransport::split(stream, &config);
        let stream = TcpTransport::unsplit(sink, stream).unwrap();
        assert_eq!(stream.local_addr().unwrap(), address);

        // A part of a frame is in the decoder.
        let (sink, mut stream) = TcpTransport::split(stream, &config);
        peer.write_all(&[0x12, 0x34, 0x00]).await.unwrap();
        assert!(matches!(stream.recv().await, Err(TransportError::Timeout)));
        assert!(TcpTransport::unsplit(sink, stream).is_none());

        let (sink, _stream) = TcpTransport::split(connected_pair().await.0, &config);
        let (_sink, stream) = TcpTransport::split(connected_pair().await.0, &config);
        assert!(TcpTransport::unsplit(sink, stream).is_none());
    }

    #[tokio::test]
    async fn the_halves_have_the_timeouts_of_the_settings() {
        let read_timeout = Some(Duration::from_millis(17));
        let write_timeout = Some(Duration::from_millis(23));
        let config = TcpConfig {
            read_timeout,
            write_timeout,
            ..TcpConfig::default()
        };
        let (stream, _peer) = connected_pair().await;

        let (sink, stream) = TcpTransport::split(stream, &config);

        assert_eq!(sink.write_timeout, write_timeout);
        assert_eq!(stream.read_timeout, read_timeout);
    }

    #[test]
    fn socket_error_is_reduced_to_its_bounded_kind() {
        let observation = classify_peek(Poll::Ready(Err(io::Error::from(
            ErrorKind::ConnectionReset,
        ))));

        assert_eq!(
            observation,
            TcpIdleObservation::SocketError(ErrorKind::ConnectionReset)
        );
    }
}
