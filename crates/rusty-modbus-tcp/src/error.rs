//! Transport error types.

use rusty_modbus_frame::{FrameError, FrameHeader};
use rusty_modbus_types::FunctionCode;

/// Errors that can occur during transport operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransportError {
    /// Underlying I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Frame-level error (decode, encode, CRC, protocol ID).
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),

    /// A received frame was bad, and the bytes held have been dropped. The transport
    /// still works, so only the request that waited for an answer has failed.
    ///
    /// A client on a serial port gives this for a frame with a wrong CRC or with no valid
    /// length, and for one that does not answer the request.
    #[error("bad frame dropped: {error}")]
    FrameDropped {
        /// The header that the failed request was sent with. Another request may have
        /// been sent since.
        request: FrameHeader,
        /// What was wrong with the frame.
        #[source]
        error: FrameError,
    },

    /// No answer came within the time that the transport gives a device to answer. Only
    /// this request has failed.
    ///
    /// An RTU client gives this, on a serial port and over TCP. A serial port still works
    /// then. An RTU-over-TCP connection closes, because nothing in a late answer would
    /// tell which request it is for.
    #[error("no answer in time")]
    NoAnswer {
        /// The header that the failed request was sent with. Another request may be
        /// waiting to be sent.
        request: FrameHeader,
    },

    /// The line did not become free in time, so nothing of the request was sent.
    ///
    /// A client on a serial port gives this when a request may not go out yet because of
    /// what came before it. Trying again does not make that wait longer.
    #[error("the line is busy, nothing was sent")]
    LineBusy,

    /// Operation timed out.
    #[error("operation timed out")]
    Timeout,

    /// Connection was closed by the remote peer.
    #[error("disconnected")]
    Disconnected,

    /// Connection denied by access control.
    #[error("access denied")]
    AccessDenied,

    /// TLS handshake failure (used by `modbus-tls`, defined here for `TransportError` unification).
    #[error("TLS handshake failed: {0}")]
    TlsHandshake(String),

    /// Authorization denied by server policy.
    #[error("authorization denied for role {role:?} on {function_code}")]
    AuthorizationDenied {
        /// Client role from certificate (if any).
        role: Option<String>,
        /// The function code that was denied.
        function_code: FunctionCode,
    },
}

/// TCP-specific error type (wraps `TransportError` for TCP context).
pub type TcpError = TransportError;
