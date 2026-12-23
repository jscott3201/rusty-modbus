//! Client error types.

use std::io;

use rusty_modbus_codec::EncodeError;
use rusty_modbus_codec::response::ExceptionResponse;
use rusty_modbus_core::client::{CloseReason, Reason, SubmitError};
use rusty_modbus_tcp::TransportError;

/// Why a request, or a new connection, failed.
///
/// [`sending_began`](Self::sending_began) says whether a write can have reached the device, or
/// can still do so.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// No answer came in time, or sending took too long.
    ///
    /// The result of a write is unknown, see [`sending_began`](Self::sending_began). If sending
    /// took too long on Modbus/TCP or RTU over TCP, the connection is closed.
    #[error("request timed out")]
    Timeout,

    /// The request waited too long for its turn, and nothing was sent.
    #[error("the request was not sent: the connection or the line was busy")]
    NotSent,

    /// The device answered with an exception.
    ///
    /// `Acknowledge` (`0x05`) means that the device has accepted the request and is still at
    /// work on it. The client does not count it as success, and does not send the request
    /// again.
    #[error("Modbus exception: {0:?}")]
    Exception(ExceptionResponse),

    /// What came back is damaged, or is no answer to the request.
    ///
    /// The reason is one of [`WrongUnit`](Reason::WrongUnit),
    /// [`WrongAnswer`](Reason::WrongAnswer), [`UnusedBits`](Reason::UnusedBits),
    /// [`WrongCrc`](Reason::WrongCrc) and [`NoLength`](Reason::NoLength). It has the expected
    /// and the received value.
    #[error("bad answer: {0}")]
    BadAnswer(Reason),

    /// Sending the request failed. A part of it may have left. On Modbus/TCP and RTU over TCP,
    /// the connection is closed.
    #[error("sending failed: {0}")]
    SendFailed(#[source] io::Error),

    /// The connection closed before the answer came.
    #[error("the connection closed: {reason}")]
    Closed {
        /// What led to that.
        reason: CloseReason,
        /// Whether sending this request had begun.
        sending_began: bool,
    },

    /// The client was shut down or aborted before the answer came.
    #[error("the client is shutting down")]
    ShuttingDown {
        /// Whether sending this request had begun.
        sending_began: bool,
    },

    /// The connection is closed, or the client has been shut down. A new connection needs a
    /// new client.
    #[error("not connected")]
    NotConnected,

    /// No connection could be made.
    #[error("cannot connect: {0}")]
    Connect(#[from] TransportError),

    /// The arguments of the request are outside the limits of the protocol.
    #[error("request encode error: {0}")]
    Encode(#[from] EncodeError),

    /// The client cannot send this request.
    #[error("request refused: {0}")]
    Refused(#[from] SubmitError),

    /// A function that cannot be broadcast was asked for unit 0, which means all units.
    #[error("read operations are not allowed on broadcast unit ID (0x00)")]
    BroadcastReadNotAllowed,

    /// The request failed in a way after which it may be sent again, and no retry is left or
    /// could be sent. This comes only if [`RetryConfig`](crate::RetryConfig) allows retries.
    #[error("retries exhausted after {attempts} attempts: {last_error}")]
    RetriesExhausted {
        /// How often sending began.
        attempts: u32,
        /// What went wrong in the last attempt.
        last_error: Box<ClientError>,
    },

    /// A page of the device identification says that the next page does not start after it.
    #[error(
        "invalid device identification continuation: next object ID {next_object_id:#04x} did not advance past {previous_object_id:#04x}"
    )]
    InvalidDeviceIdentificationContinuation {
        /// Object ID used for the request that produced the response.
        previous_object_id: u8,
        /// Continuation object ID returned by the server.
        next_object_id: u8,
    },

    /// The basic device identification has more pages than the client follows.
    #[error("device identification pagination exceeded {limit} response pages")]
    DeviceIdentificationPaginationLimit {
        /// Maximum number of response pages followed for the request.
        limit: u8,
    },
}

impl ClientError {
    /// Whether sending the request had begun, in any attempt.
    ///
    /// If it had, the result of a write is unknown: it may have been carried out, or still be on
    /// its way. To be sure that no more of it is sent, close the connection with
    /// [`abort`](crate::ModbusClient::abort). If sending had not begun, nothing was sent, and it
    /// is safe to make the request again.
    #[must_use]
    pub const fn sending_began(&self) -> bool {
        match self {
            Self::Closed { sending_began, .. } | Self::ShuttingDown { sending_began } => {
                *sending_began
            }
            Self::Timeout
            | Self::Exception(_)
            | Self::BadAnswer(_)
            | Self::SendFailed(_)
            | Self::RetriesExhausted { .. }
            | Self::InvalidDeviceIdentificationContinuation { .. }
            | Self::DeviceIdentificationPaginationLimit { .. } => true,
            Self::NotSent
            | Self::NotConnected
            | Self::Connect(_)
            | Self::Encode(_)
            | Self::Refused(_)
            | Self::BroadcastReadNotAllowed => false,
        }
    }
}
