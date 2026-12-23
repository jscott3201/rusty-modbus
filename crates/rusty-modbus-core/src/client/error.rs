//! Why a request was refused, why it failed, and why a connection cannot be used.

use core::fmt;

use rusty_modbus_types::ExceptionCode;

use crate::mbap::HeaderError;
use crate::rtu::assembler::DiscardReason;
use crate::rtu::{AnswerError, LengthError};

/// Why a client did not take a request. Nothing was sent, and no result follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SubmitError {
    /// As many requests as allowed are on their way. Try again when one is done.
    Full,
    /// The connection is closed. A new one needs a new client.
    Closed,
    /// The PDU has no function code.
    EmptyPdu,
    /// The PDU has more than 253 bytes.
    PduTooLong {
        /// The size of the PDU.
        length: usize,
    },
    /// The function code is 0, which is not valid (V1.1b3, §4.1), or it has the exception bit
    /// set, so that no answer can be told from an exception.
    FunctionCode(u8),
    /// The unit is 0, which means all of them, and the function is not one that can be
    /// broadcast. These are 0x05, 0x06, 0x08, 0x0F, 0x10, 0x15 and 0x16.
    NoBroadcast {
        /// The function code of the request.
        function_code: u8,
    },
    /// The unit is above 247, which a serial line does not have.
    UnitId(u8),
    /// Nothing tells how long the answer will be. A custom function, and a type of FC 0x2B
    /// other than 0x0E, needs [`Request::answer_length`](super::Request::answer_length).
    AnswerLength(LengthError),
    /// [`Repeat::AsRead`](super::Repeat::AsRead) was asked for a standard function that
    /// writes.
    NotARead {
        /// The function code of the request.
        function_code: u8,
    },
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("as many requests as allowed are on their way"),
            Self::Closed => f.write_str("the connection is closed"),
            Self::EmptyPdu => f.write_str("PDU is empty"),
            Self::PduTooLong { length } => write!(f, "PDU of {length} bytes is above 253"),
            Self::FunctionCode(code) => write!(f, "function code {code:#04X} is not 1 to 0x7F"),
            Self::NoBroadcast { function_code } => {
                write!(f, "function code {function_code:#04X} cannot be broadcast")
            }
            Self::UnitId(unit_id) => write!(f, "unit {unit_id} is above 247"),
            Self::AnswerLength(error) => write!(f, "{error}"),
            Self::NotARead { function_code } => {
                write!(f, "function code {function_code:#04X} is a write")
            }
        }
    }
}

impl core::error::Error for SubmitError {}

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Error {
    /// What went wrong. If a repeat could not be sent, this is what went wrong before it.
    pub reason: Reason,
    /// How often sending began. This stops at [`u32::MAX`].
    pub attempts: u32,
    /// Whether the request may be sent again after this [`reason`](Self::reason). It was not,
    /// because [`Retries`](super::Retries) allows no more, or because the repeat could not be
    /// sent.
    pub repeatable: bool,
}

impl Error {
    /// Whether sending had begun in any attempt.
    ///
    /// If it had, a write may have reached the device. If not, the request was not sent, and
    /// it is safe to make it again.
    #[must_use]
    pub const fn sending_began(&self) -> bool {
        self.attempts > 0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.attempts {
            0 => write!(f, "{}, and nothing was sent", self.reason),
            1 => write!(f, "{}", self.reason),
            attempts => write!(f, "{} after {attempts} attempts", self.reason),
        }
    }
}

impl core::error::Error for Error {}

/// What went wrong with a request, or with one attempt to send it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// Its turn to be sent did not come in time. The line or the connection was busy.
    NotSent,
    /// The host reported that sending failed. A part of the frame may have left.
    SendFailed,
    /// Sending took too long. A part of the frame may have left.
    SendTimeout,
    /// No answer came in time.
    NoAnswer,
    /// The device answered with an exception.
    Exception(ExceptionCode),
    /// The frame has the transaction number of the request, but comes from another unit.
    WrongUnit {
        /// The unit that the request went to.
        expected: u8,
        /// The unit in the frame.
        actual: u8,
    },
    /// The frame does not answer the request.
    WrongAnswer(AnswerError),
    /// The answer to a read of bits sets some that were not asked for.
    UnusedBits {
        /// The bits of the last byte that have to be 0.
        mask: u8,
        /// The last byte.
        actual: u8,
    },
    /// A frame had a wrong CRC.
    WrongCrc {
        /// The CRC of the bytes.
        expected: u16,
        /// The CRC in the frame.
        actual: u16,
    },
    /// The length of a frame could not be found.
    NoLength(LengthError),
    /// The timed assembler threw a frame away.
    Discarded(DiscardReason),
    /// The connection closed, or ended.
    Closed(CloseReason),
    /// The caller gave up.
    Cancelled,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSent => f.write_str("the turn of the request did not come in time"),
            Self::SendFailed => f.write_str("sending failed"),
            Self::SendTimeout => f.write_str("sending took too long"),
            Self::NoAnswer => f.write_str("no answer came in time"),
            Self::Exception(code) => write!(f, "exception {:#04X}: {code}", code.code()),
            Self::WrongUnit { expected, actual } => {
                write!(f, "answer from unit {actual}, expected {expected}")
            }
            Self::WrongAnswer(error) => write!(f, "not the answer to the request: {error}"),
            Self::UnusedBits { mask, actual } => {
                write!(f, "last byte {actual:#04X} sets unused bits of {mask:#04X}")
            }
            Self::WrongCrc { expected, actual } => {
                write!(
                    f,
                    "CRC mismatch: expected {expected:#06X}, got {actual:#06X}"
                )
            }
            Self::NoLength(error) => write!(f, "{error}"),
            Self::Discarded(DiscardReason::InterCharacterGap) => {
                f.write_str("a frame was broken by a gap")
            }
            Self::Discarded(DiscardReason::Overlength) => {
                f.write_str("a frame had more than 256 bytes")
            }
            Self::Discarded(DiscardReason::TooShort) => {
                f.write_str("a frame had fewer than 4 bytes")
            }
            Self::Discarded(DiscardReason::CrcMismatch) => f.write_str("a frame had a wrong CRC"),
            Self::Closed(reason) => write!(f, "the connection closed: {reason}"),
            Self::Cancelled => f.write_str("the caller gave up"),
        }
    }
}

/// Why a connection cannot be used any more.
///
/// It says what led to that. The request that it happened to fails with the [`Reason`] that
/// has the details, and all others with [`Reason::Closed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseReason {
    /// The host said that the connection ended.
    Ended,
    /// A frame was not sent to its end, so the peer still waits for the rest of it.
    SendingStopped,
    /// An MBAP header cannot be right, so nothing tells where the next frame starts.
    Header(HeaderError),
    /// No answer came in time.
    NoAnswer,
    /// A frame did not answer its request.
    WrongAnswer,
    /// An RTU frame had a wrong CRC, or its length could not be found.
    BadFrame,
    /// RTU bytes arrived that no request had asked for.
    UnaskedBytes,
    /// An RTU request had to go out while the answer to one that its caller gave up could
    /// still come.
    AnswerOutstanding,
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended => f.write_str("it ended"),
            Self::SendingStopped => f.write_str("a frame was sent only in part"),
            Self::Header(error) => write!(f, "{error}"),
            Self::NoAnswer => f.write_str("no answer came in time"),
            Self::WrongAnswer => f.write_str("a frame did not answer its request"),
            Self::BadFrame => f.write_str("a frame was damaged"),
            Self::UnaskedBytes => f.write_str("bytes arrived with no request pending"),
            Self::AnswerOutstanding => {
                f.write_str("the answer to an earlier request can still come")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    const NO_LENGTH: LengthError = LengthError::Unknown {
        function_code: 0x41,
    };

    #[test]
    fn a_refused_request_says_why() {
        let refused = [
            (
                SubmitError::Full,
                "as many requests as allowed are on their way",
            ),
            (SubmitError::Closed, "the connection is closed"),
            (SubmitError::EmptyPdu, "PDU is empty"),
            (
                SubmitError::PduTooLong { length: 254 },
                "PDU of 254 bytes is above 253",
            ),
            (
                SubmitError::FunctionCode(0x83),
                "function code 0x83 is not 1 to 0x7F",
            ),
            (
                SubmitError::NoBroadcast { function_code: 3 },
                "function code 0x03 cannot be broadcast",
            ),
            (SubmitError::UnitId(248), "unit 248 is above 247"),
            (
                SubmitError::AnswerLength(NO_LENGTH),
                "no length rule for function code 0x41",
            ),
            (
                SubmitError::NotARead { function_code: 6 },
                "function code 0x06 is a write",
            ),
        ];
        for (error, text) in refused {
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn a_failed_request_says_why() {
        let busy = Reason::Exception(ExceptionCode::ServerDeviceBusy);
        let count = AnswerError::Count {
            expected: 2,
            actual: 4,
        };
        let failed = [
            (
                Reason::NotSent,
                "the turn of the request did not come in time",
            ),
            (Reason::SendFailed, "sending failed"),
            (Reason::SendTimeout, "sending took too long"),
            (Reason::NoAnswer, "no answer came in time"),
            (busy, "exception 0x06: Server Device Busy"),
            (
                Reason::WrongUnit {
                    expected: 1,
                    actual: 9,
                },
                "answer from unit 9, expected 1",
            ),
            (
                Reason::WrongAnswer(count),
                "not the answer to the request: 4 bytes, expected 2",
            ),
            (
                Reason::UnusedBits {
                    mask: 0xF8,
                    actual: 0x08,
                },
                "last byte 0x08 sets unused bits of 0xF8",
            ),
            (
                Reason::WrongCrc {
                    expected: 0x1234,
                    actual: 0x0056,
                },
                "CRC mismatch: expected 0x1234, got 0x0056",
            ),
            (
                Reason::NoLength(NO_LENGTH),
                "no length rule for function code 0x41",
            ),
            (
                Reason::Discarded(DiscardReason::InterCharacterGap),
                "a frame was broken by a gap",
            ),
            (
                Reason::Discarded(DiscardReason::Overlength),
                "a frame had more than 256 bytes",
            ),
            (
                Reason::Discarded(DiscardReason::TooShort),
                "a frame had fewer than 4 bytes",
            ),
            (
                Reason::Discarded(DiscardReason::CrcMismatch),
                "a frame had a wrong CRC",
            ),
            (
                Reason::Closed(CloseReason::Ended),
                "the connection closed: it ended",
            ),
            (Reason::Cancelled, "the caller gave up"),
        ];
        for (reason, text) in failed {
            assert_eq!(reason.to_string(), text);
        }
        for (attempts, text) in [
            (0, "sending failed, and nothing was sent"),
            (1, "sending failed"),
            (3, "sending failed after 3 attempts"),
        ] {
            let error = Error {
                reason: Reason::SendFailed,
                attempts,
                repeatable: false,
            };
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn a_closed_connection_says_why() {
        let closed = [
            (CloseReason::Ended, "it ended"),
            (CloseReason::SendingStopped, "a frame was sent only in part"),
            (
                CloseReason::Header(HeaderError::LengthTooShort(1)),
                "MBAP length 1 is below 2",
            ),
            (CloseReason::NoAnswer, "no answer came in time"),
            (
                CloseReason::WrongAnswer,
                "a frame did not answer its request",
            ),
            (CloseReason::BadFrame, "a frame was damaged"),
            (
                CloseReason::UnaskedBytes,
                "bytes arrived with no request pending",
            ),
            (
                CloseReason::AnswerOutstanding,
                "the answer to an earlier request can still come",
            ),
        ];
        for (reason, text) in closed {
            assert_eq!(reason.to_string(), text);
        }
    }
}
