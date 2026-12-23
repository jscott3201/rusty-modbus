//! Error types.

use std::time::Duration;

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

/// Why a serial port could not be opened.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RtuError {
    /// The port cannot be opened, or does not take the configuration.
    #[error("serial port error: {0}")]
    SerialPort(String),
}
