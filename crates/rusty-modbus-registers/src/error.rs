//! Errors for descriptions, reads, writes and grouping.

use crate::group::Span;

/// Why the description of a point was refused.
///
/// A name in a variant is the field's path in the saved form, such as
/// `word_order` or `scale.from_register.address`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PointError {
    /// This kind of point needs the field.
    Missing(&'static str),
    /// The field does not apply to this kind of point.
    DoesNotApply(&'static str),
    /// The data type is not possible there. A bit table holds only `bit`, a scale
    /// register holds a number, and `power_of_ten` needs an integer type.
    DataType(&'static str),
    /// The number is infinite or not a number.
    NotFinite(&'static str),
    /// The number is not one that the field can hold: a `not_available` that the
    /// data type cannot hold, an integer over 64 bits, or a `length` outside 1 to 125.
    OutOfRange(&'static str),
    /// The registers run past address 65535.
    PastLastAddress(&'static str),
    /// The mask is not one run of adjacent bits inside the raw number, or has more
    /// than one bit on a `bit` point.
    Mask,
    /// `factor` is 0.
    ZeroFactor,
    /// `low` is above `high`.
    LowAboveHigh,
}

impl core::fmt::Display for PointError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Missing(field) => write!(f, "this point needs `{field}`"),
            Self::DoesNotApply(field) => write!(f, "`{field}` does not apply to this point"),
            Self::DataType(field) => write!(f, "`{field}` is not possible here"),
            Self::NotFinite(field) => write!(f, "`{field}` is not a finite number"),
            Self::OutOfRange(field) => write!(f, "`{field}` is out of range"),
            Self::PastLastAddress(field) => {
                write!(f, "the registers from `{field}` run past address 65535")
            }
            Self::Mask => f.write_str("`mask` is not one run of adjacent bits that fits the point"),
            Self::ZeroFactor => f.write_str("`scale.factor` is 0"),
            Self::LowAboveHigh => f.write_str("`plausible.low` is above `plausible.high`"),
        }
    }
}

impl core::error::Error for PointError {}

/// Why registers could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// A bit was given for a point in a register table, or registers for one in a
    /// bit table.
    WrongTable,
    /// The number of registers is not the point's.
    RegisterCount {
        /// Registers that the point occupies.
        expected: usize,
        /// Registers given.
        actual: usize,
    },
    /// The contents of the scale register are missing, of the wrong length, or
    /// given for a point without one.
    ScaleRegisterCount {
        /// Registers that the scale register occupies, or 0 without one.
        expected: usize,
        /// Registers given.
        actual: usize,
    },
    /// The memory for text is too small.
    TextBufferTooSmall {
        /// Bytes needed.
        required: usize,
        /// Bytes given.
        available: usize,
    },
}

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::WrongTable => f.write_str(WRONG_TABLE),
            Self::RegisterCount { expected, actual } => {
                write!(f, "expected {expected} registers, got {actual}")
            }
            Self::ScaleRegisterCount { expected, actual } => {
                write!(f, "expected {expected} scale registers, got {actual}")
            }
            Self::TextBufferTooSmall {
                required,
                available,
            } => write!(
                f,
                "text buffer too small: need {required} bytes, have {available}"
            ),
        }
    }
}

impl core::error::Error for DecodeError {}

/// Why a value was not encoded. Nothing was written to the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// A bit was asked of a point in a register table, or registers of one in a
    /// bit table.
    WrongTable,
    /// The output does not have the point's number of registers.
    RegisterCount {
        /// Registers that the point occupies.
        expected: usize,
        /// Registers given.
        actual: usize,
    },
    /// The contents of the scale register are missing, of the wrong length, or
    /// given for a point without one.
    ScaleRegisterCount {
        /// Registers that the scale register occupies, or 0 without one.
        expected: usize,
        /// Registers given.
        actual: usize,
    },
    /// The point has a mask, and writing the register would overwrite its other bits.
    Masked,
    /// The value is of the wrong kind: an integer point without `scale` takes only
    /// an integer, for example.
    WrongKind,
    /// The value is infinite or not a number.
    NotFinite,
    /// The value is outside `plausible`.
    Implausible,
    /// The value is inside `plausible`, but its rounded raw number would read back
    /// as outside it, or as infinite.
    ReadsBackImplausible,
    /// The data type cannot hold the raw number.
    OutOfRange,
    /// The raw number equals `not_available`.
    EqualsNotAvailable,
    /// The text is longer than two bytes for each register.
    TextTooLong {
        /// Bytes that the point holds.
        maximum: usize,
        /// Bytes in the text.
        length: usize,
    },
    /// The text holds a zero byte or ends in a space, so it would not read back.
    TextReadsBackDifferently,
    /// The scale register has no value at the moment.
    ScaleNotAvailable,
}

impl core::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::WrongTable => f.write_str(WRONG_TABLE),
            Self::RegisterCount { expected, actual } => {
                write!(f, "expected room for {expected} registers, got {actual}")
            }
            Self::ScaleRegisterCount { expected, actual } => {
                write!(f, "expected {expected} scale registers, got {actual}")
            }
            Self::Masked => f.write_str("a point with a mask cannot be written"),
            Self::WrongKind => f.write_str("the point does not take this kind of value"),
            Self::NotFinite => f.write_str("the value is not a finite number"),
            Self::Implausible => f.write_str("the value is outside the plausible range"),
            Self::ReadsBackImplausible => {
                f.write_str("the value would read back as outside the plausible range")
            }
            Self::OutOfRange => f.write_str("the data type cannot hold the raw number"),
            Self::EqualsNotAvailable => {
                f.write_str("the raw number is the one that means not available")
            }
            Self::TextTooLong { maximum, length } => {
                write!(f, "text too long: {length} bytes (maximum {maximum})")
            }
            Self::TextReadsBackDifferently => {
                f.write_str("text with a zero byte or a space at its end would not read back")
            }
            Self::ScaleNotAvailable => f.write_str("the scale register has no value"),
        }
    }
}

impl core::error::Error for EncodeError {}

/// Why things to read were not grouped into requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupError {
    /// This field of `ReadLimits` is 0, or above what the protocol allows.
    OutOfRange(&'static str),
    /// One thing is longer than the largest request, and a value is never split.
    TooLong {
        /// The first such thing in the caller's order.
        span: Span,
        /// Registers or bits in the largest request.
        maximum: u16,
    },
}

impl core::fmt::Display for GroupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::OutOfRange(field) => write!(f, "`{field}` is out of range"),
            Self::TooLong { span, maximum } => write!(
                f,
                "too long for one request: {} from address {} in {:?} (maximum {maximum})",
                span.count(),
                span.address().0,
                span.table()
            ),
        }
    }
}

impl core::error::Error for GroupError {}

const WRONG_TABLE: &str = "a bit table holds a bit, and a register table holds registers";
