//! Length rules for RTU frames on a byte stream.

use rusty_modbus_types::MAX_PDU_SIZE;

/// Direction of incoming frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Incoming frames are requests.
    Request,
    /// Incoming frames are responses.
    Response,
}

/// Why no frame length can be derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthError {
    /// No frame length can be derived for the function form.
    Indeterminate {
        /// Function code whose request or response grammar is not length-derivable.
        function_code: u8,
    },
    /// The declared frame shape exceeds the RTU PDU bound.
    InvalidLength {
        /// PDU length implied by the frame's count fields.
        length: usize,
        /// Maximum legal PDU length.
        maximum: usize,
    },
}

/// Derive the PDU length of the frame at the start of `src`, which holds at
/// least two bytes. `Ok(None)` means that more bytes are needed.
///
/// # Errors
///
/// Returns [`LengthError`] when the function has no known length or the length
/// exceeds the PDU bound.
///
/// # Panics
///
/// Panics when `src` holds fewer than two bytes.
pub fn strict_pdu_length(src: &[u8], direction: Direction) -> Result<Option<usize>, LengthError> {
    let function_code = src[1];
    if function_code & 0x80 != 0 {
        return match direction {
            Direction::Response if strict_supports_standard_base_function(function_code & 0x7F) => {
                Ok(Some(2))
            }
            Direction::Request | Direction::Response => Err(indeterminate(function_code)),
        };
    }

    match (function_code, direction) {
        (0x01..=0x04, Direction::Request)
        | (0x05 | 0x06, _)
        | (0x0B | 0x0F | 0x10, Direction::Response) => Ok(Some(5)),
        (0x01..=0x04 | 0x0C | 0x11 | 0x17, Direction::Response) | (0x14 | 0x15, _) => {
            pdu_length_from_u8_count(src, 2, 2)
        }
        (0x07 | 0x0B | 0x0C | 0x11, Direction::Request) => Ok(Some(1)),
        (0x07, Direction::Response) => Ok(Some(2)),
        (0x08, _) => diagnostic_pdu_length(src),
        (0x0F | 0x10, Direction::Request) => pdu_length_from_u8_count(src, 6, 6),
        (0x16, _) => Ok(Some(7)),
        (0x17, Direction::Request) => pdu_length_from_u8_count(src, 10, 10),
        (0x18, Direction::Request) => Ok(Some(3)),
        (0x18, Direction::Response) => pdu_length_from_u16_count(src, 3, 2),
        (0x2B, Direction::Request) => mei_request_pdu_length(src),
        (0x2B, Direction::Response) => mei_response_pdu_length(src),
        _ => Err(indeterminate(function_code)),
    }
}

const fn strict_supports_standard_base_function(function_code: u8) -> bool {
    matches!(
        function_code,
        0x01..=0x08
            | 0x0B
            | 0x0C
            | 0x0F..=0x11
            | 0x14..=0x18
            | 0x2B
    )
}

fn pdu_length_from_u8_count(
    src: &[u8],
    base_pdu_len: usize,
    count_adu_index: usize,
) -> Result<Option<usize>, LengthError> {
    let Some(&count) = src.get(count_adu_index) else {
        return Ok(None);
    };
    let length = base_pdu_len + usize::from(count);
    validate_strict_pdu_length(length)?;
    Ok(Some(length))
}

fn pdu_length_from_u16_count(
    src: &[u8],
    base_pdu_len: usize,
    count_adu_index: usize,
) -> Result<Option<usize>, LengthError> {
    let Some(bytes) = src.get(count_adu_index..count_adu_index + 2) else {
        return Ok(None);
    };
    let count = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
    let length = base_pdu_len + count;
    validate_strict_pdu_length(length)?;
    Ok(Some(length))
}

fn diagnostic_pdu_length(src: &[u8]) -> Result<Option<usize>, LengthError> {
    let Some(bytes) = src.get(2..4) else {
        return Ok(None);
    };
    let sub_function = u16::from_be_bytes([bytes[0], bytes[1]]);

    // Return Query Data (0x0000) is variable. Force Listen Only Mode (0x0004)
    // has no normal response. Every other sub-function represented by the
    // current standard type has exactly one two-byte data word.
    match sub_function {
        0x0001..=0x0003 | 0x000A..=0x0012 | 0x0014 => Ok(Some(5)),
        _ => Err(indeterminate(0x08)),
    }
}

fn mei_request_pdu_length(src: &[u8]) -> Result<Option<usize>, LengthError> {
    let Some(&mei_type) = src.get(2) else {
        return Ok(None);
    };
    if mei_type == 0x0E {
        Ok(Some(4))
    } else {
        Err(indeterminate(0x2B))
    }
}

fn mei_response_pdu_length(src: &[u8]) -> Result<Option<usize>, LengthError> {
    let Some(&mei_type) = src.get(2) else {
        return Ok(None);
    };
    if mei_type != 0x0E {
        return Err(indeterminate(0x2B));
    }
    let Some(&object_count) = src.get(7) else {
        return Ok(None);
    };

    let mut pdu_len = 7usize;
    let minimum = pdu_len + usize::from(object_count) * 2;
    validate_strict_pdu_length(minimum)?;

    for _ in 0..object_count {
        let object_adu_index = 1 + pdu_len;
        let Some(header) = src.get(object_adu_index..object_adu_index + 2) else {
            return Ok(None);
        };
        pdu_len += 2 + usize::from(header[1]);
        validate_strict_pdu_length(pdu_len)?;
    }

    Ok(Some(pdu_len))
}

fn validate_strict_pdu_length(length: usize) -> Result<(), LengthError> {
    if length > MAX_PDU_SIZE {
        return Err(LengthError::InvalidLength {
            length,
            maximum: MAX_PDU_SIZE,
        });
    }
    Ok(())
}

const fn indeterminate(function_code: u8) -> LengthError {
    LengthError::Indeterminate { function_code }
}
