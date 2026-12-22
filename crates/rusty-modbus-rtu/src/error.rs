//! RTU transport error types.

use std::time::Duration;

use rusty_modbus_frame::FrameError;
use rusty_modbus_tcp::TransportError;

/// Why an RTU configuration is not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RtuConfigError {
    /// A baud rate of zero cannot be used for timing calculations or a serial port.
    #[error("RTU baud rate must be greater than zero")]
    ZeroBaudRate,

    /// The quiet time is shorter than t3.5, the silence that any request needs before it.
    #[error("RTU quiet time {quiet_time:?} is shorter than t3.5, {t3_5:?}")]
    QuietTimeTooShort {
        /// The quiet time that was asked for.
        quiet_time: Duration,
        /// t3.5 at the baud rate and character format of the line.
        t3_5: Duration,
    },
}

/// Errors that can occur during RTU transport operations.
#[derive(Debug, thiserror::Error)]
pub enum RtuError {
    /// Underlying I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Frame-level error (decode, encode, CRC).
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),

    /// Operation timed out.
    #[error("operation timed out")]
    Timeout,

    /// Connection was closed or serial port disconnected.
    #[error("disconnected")]
    Disconnected,

    /// Serial port configuration or access error.
    #[error("serial port error: {0}")]
    SerialPort(String),
}

impl From<RtuError> for TransportError {
    fn from(err: RtuError) -> Self {
        match err {
            RtuError::Io(e) => TransportError::Io(e),
            RtuError::Frame(e) => TransportError::Frame(e),
            RtuError::Timeout => TransportError::Timeout,
            RtuError::Disconnected => TransportError::Disconnected,
            RtuError::SerialPort(msg) => TransportError::Io(std::io::Error::other(msg)),
        }
    }
}
