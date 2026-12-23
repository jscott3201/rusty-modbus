//! Transport split traits for concurrent pipelining.
//!
//! Transports expose independent read/write halves, so that one side can send while the
//! other one receives. Uses native async fn in
//! traits (RPITIT, Rust 1.85+) — no `async_trait` crate.

use std::any::Any;
use std::future::Future;

use rusty_modbus_frame::Frame;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::error::TransportError;

/// A stream on top of a TCP connection, such as one with TLS.
///
/// The client of `rusty-modbus-client` finds the socket below a `Box<dyn OverTcp>`. It needs that
/// so that a write which failed does not leave after the connection was closed.
///
/// A `Box<dyn OverTcp>` is also a `Box<dyn Any>`, which gives the stream back in its own type.
pub trait OverTcp: AsyncRead + AsyncWrite + Any + Send + Unpin {
    /// The connection below.
    fn socket(&self) -> &TcpStream;
}

/// Write half of a transport — sends framed PDUs.
pub trait TransportSink: Send {
    /// Send a complete frame to the remote peer.
    ///
    /// An error or cancellation may occur after part or all of the frame was
    /// written. Callers must not infer zero transmitted bytes from the result.
    fn send(&mut self, frame: Frame) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Tell the peer that nothing more comes. The other direction stays open.
    ///
    /// An implementation first sends what an interrupted [`send`](Self::send) has left. Then
    /// it ends its side in the way of its transport: TCP ends the stream, and TLS sends the
    /// alert `close_notify` before that (RFC 8446, §6.1). It does not wait for an answer.
    ///
    /// This can wait for a peer that does not read, so set a limit. A call that was dropped
    /// can be made again. After the first call, do not call [`send`](Self::send) any more.
    ///
    /// Unless an implementation has its own, this does nothing. That is right for a transport
    /// without an end, such as a serial line. Otherwise the peer sees the end only when the
    /// transport is dropped, and may take it for a fault. A sink around another one has to pass
    /// the call on.
    fn close(&mut self) -> impl Future<Output = Result<(), TransportError>> + Send {
        std::future::ready(Ok(()))
    }
}

/// Read half of a transport — receives framed PDUs.
pub trait TransportStream: Send {
    /// Receive the next complete frame from the remote peer.
    ///
    /// Returns `Err(TransportError::Disconnected)` when the connection is closed.
    /// After [`TransportError::Timeout`] the transport still works. Any other error ends it.
    fn recv(&mut self) -> impl Future<Output = Result<Frame, TransportError>> + Send;
}

/// Factory for creating connected transport halves.
pub trait TransportConnect: Send {
    /// The write half type.
    type Sink: TransportSink;
    /// The read half type.
    type Stream: TransportStream;

    /// Establish a connection and return split (sink, stream) halves.
    fn connect(
        config: crate::config::TcpConfig,
        addr: std::net::SocketAddr,
    ) -> impl Future<Output = Result<(Self::Sink, Self::Stream), TransportError>> + Send;
}
