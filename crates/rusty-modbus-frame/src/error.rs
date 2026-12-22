//! Frame-layer error types.

use std::io;

use rusty_modbus_codec::DecodeError;
use rusty_modbus_core::mbap::{self, HeaderError};
use rusty_modbus_core::rtu::{AduError, AnswerError, LengthError};
use rusty_modbus_types::{MAX_PDU_SIZE, RTU_CRC_LEN};

/// Errors that can occur during frame-level decode/encode.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FrameError {
    /// MBAP protocol identifier is not 0x0000.
    #[error("invalid MBAP protocol identifier: {0:#06X}")]
    InvalidProtocolId(u16),

    /// MBAP length field exceeds maximum PDU size.
    #[error("MBAP length overflow: {0}")]
    LengthOverflow(u16),

    /// MBAP length field cannot contain the Unit Identifier plus a function code.
    #[error("invalid MBAP length: {declared} (minimum {minimum})")]
    InvalidLength {
        /// Declared MBAP length field value.
        declared: u16,
        /// Minimum valid MBAP length field value.
        minimum: u16,
    },

    /// MBAP length field does not match the encoded payload size.
    #[error("MBAP length mismatch: declared {declared}, actual {actual}")]
    LengthMismatch {
        /// Declared MBAP length field value.
        declared: u16,
        /// Actual length field value implied by the Unit Identifier and PDU bytes.
        actual: u16,
    },

    /// PDU payload is too short to contain the function code.
    #[error("invalid PDU length: {length} (minimum {minimum})")]
    InvalidPduLength {
        /// Actual PDU length in bytes.
        length: usize,
        /// Minimum valid PDU length in bytes.
        minimum: usize,
    },

    /// PDU payload exceeds the Modbus maximum size.
    #[error("PDU length overflow: {length} (maximum {maximum})")]
    PduLengthOverflow {
        /// Actual PDU length in bytes.
        length: usize,
        /// Maximum valid PDU length in bytes.
        maximum: usize,
    },

    /// RTU CRC-16 mismatch.
    #[error("CRC mismatch: expected {expected:#06X}, got {actual:#06X}")]
    CrcMismatch {
        /// Expected CRC value.
        expected: u16,
        /// Actual CRC value from the frame.
        actual: u16,
    },

    /// Nothing gives the length of an RTU frame with this function, or with its
    /// sub-function or type.
    #[error("indeterminate RTU frame length for function code {function_code:#04X}")]
    IndeterminateRtuFrameLength {
        /// Function code of the frame, or of the request whose answer has no length.
        function_code: u8,
    },

    /// An RTU frame says that its PDU is longer than a PDU can be.
    #[error("invalid RTU frame length: PDU of {length} bytes (maximum {maximum})")]
    InvalidRtuFrameLength {
        /// PDU length by the counts in the frame, or by the caller's length rule.
        length: usize,
        /// Maximum legal PDU length.
        maximum: usize,
    },

    /// An RTU frame with a right CRC, from the unit that was asked, does not answer the
    /// request.
    #[error("not the answer to the request: {0}")]
    AnswerMismatch(#[from] AnswerError),

    /// Frame is truncated (not enough bytes).
    #[error("frame truncated")]
    Truncated,

    /// Underlying I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// PDU decode error.
    #[error("decode error: {0}")]
    Decode(#[from] DecodeError),
}

/// Minimum MBAP length field: Unit Identifier (1) + function code (1).
const MIN_MBAP_LENGTH: u16 = 2;

impl From<HeaderError> for FrameError {
    fn from(error: HeaderError) -> Self {
        match error {
            HeaderError::InvalidProtocolId(id) => Self::InvalidProtocolId(id),
            HeaderError::LengthTooShort(declared) => Self::InvalidLength {
                declared,
                minimum: MIN_MBAP_LENGTH,
            },
            HeaderError::LengthTooLong(declared) => Self::LengthOverflow(declared),
            other => unlisted(other),
        }
    }
}

impl From<mbap::EncodeError> for FrameError {
    fn from(error: mbap::EncodeError) -> Self {
        match error {
            // The Unit Identifier alone counts as 1.
            mbap::EncodeError::EmptyPdu => Self::InvalidLength {
                declared: 1,
                minimum: MIN_MBAP_LENGTH,
            },
            mbap::EncodeError::PduTooLong { length } => {
                Self::LengthOverflow(u16::try_from(length).unwrap_or(u16::MAX))
            }
            other => unlisted(other),
        }
    }
}

impl From<AduError> for FrameError {
    fn from(error: AduError) -> Self {
        match error {
            AduError::TooShort { .. } => Self::Truncated,
            AduError::TooLong { length } => Self::PduLengthOverflow {
                length: length.saturating_sub(1 + RTU_CRC_LEN),
                maximum: MAX_PDU_SIZE,
            },
            AduError::CrcMismatch { expected, actual } => Self::CrcMismatch { expected, actual },
            other => unlisted(other),
        }
    }
}

impl From<LengthError> for FrameError {
    fn from(error: LengthError) -> Self {
        match error {
            LengthError::Unknown { function_code } => {
                Self::IndeterminateRtuFrameLength { function_code }
            }
            LengthError::TooLong { length } => Self::InvalidRtuFrameLength {
                length,
                maximum: MAX_PDU_SIZE,
            },
            other => unlisted(other),
        }
    }
}

/// Keep an error for which [`FrameError`] has no variant. The core's error enums
/// are non-exhaustive, and the codecs cannot cause those that end up here.
fn unlisted(error: impl std::error::Error + Send + Sync + 'static) -> FrameError {
    FrameError::Io(io::Error::new(io::ErrorKind::InvalidData, error))
}
