//! MBAP framing, for Modbus over TCP and TLS.
//!
//! Every frame starts with a 7-byte header whose length field gives the size of
//! the rest, so a stream is cut into frames by reading headers alone.

use core::fmt;

use rusty_modbus_types::{MAX_PDU_SIZE, MBAP_HEADER_LEN, MODBUS_PROTOCOL_ID, MbapHeader};
use zerocopy::FromBytes;

/// Least value of the length field: the unit identifier and a function code.
const MIN_LENGTH: u16 = 2;
/// Greatest value of the length field: the unit identifier and the longest PDU.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the longest PDU has 253 bytes"
)]
const MAX_LENGTH: u16 = MAX_PDU_SIZE as u16 + 1;

/// A whole frame. The PDU borrows from the input.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// The header. [`MbapHeader::adu_length`] is the size of the whole frame.
    pub header: MbapHeader,
    /// The function code and its data, 1 to 253 bytes.
    pub pdu: &'a [u8],
}

/// What [`find_frame`] sees at the start of its input.
#[derive(Debug, Clone, Copy)]
pub enum Found<'a> {
    /// The frame has not all arrived. At least `missing` more bytes will come.
    Incomplete {
        /// The bytes that the header needs or, once it is there, the frame.
        missing: usize,
    },
    /// The frame is there. More bytes may follow it.
    Frame(Frame<'a>),
}

/// Finds the frame at the start of `input`.
///
/// # Errors
///
/// Returns [`HeaderError`] as soon as the header is there and is not valid. The
/// stream then has no known frame boundary, so the connection must be closed.
#[inline] // The codecs call it for every frame, from another crate.
pub fn find_frame(input: &[u8]) -> Result<Found<'_>, HeaderError> {
    let Ok((header, rest)) = MbapHeader::read_from_prefix(input) else {
        return Ok(Found::Incomplete {
            missing: MBAP_HEADER_LEN - input.len(),
        });
    };
    match header.protocol_id.get() {
        MODBUS_PROTOCOL_ID => {}
        other => return Err(HeaderError::InvalidProtocolId(other)),
    }
    match header.length.get() {
        length if length < MIN_LENGTH => return Err(HeaderError::LengthTooShort(length)),
        length if length > MAX_LENGTH => return Err(HeaderError::LengthTooLong(length)),
        _ => {}
    }

    let pdu_len = usize::from(header.pdu_length());
    Ok(match rest.get(..pdu_len) {
        Some(pdu) => Found::Frame(Frame { header, pdu }),
        None => Found::Incomplete {
            missing: pdu_len - rest.len(),
        },
    })
}

/// Makes the header for a PDU.
///
/// It is for a host that puts the header and the PDU together in its own send buffer.
/// Send both in one write. Two writes can become two TCP segments, and some devices
/// expect a whole frame in each.
///
/// # Errors
///
/// Returns [`EncodeError`] when the PDU is empty or too long.
#[inline] // As for `find_frame`.
pub fn header(
    transaction_id: u16,
    unit_id: u8,
    pdu: &[u8],
) -> Result<[u8; MBAP_HEADER_LEN], EncodeError> {
    let length = pdu.len();
    if length == 0 {
        return Err(EncodeError::EmptyPdu);
    }
    u16::try_from(length)
        .ok()
        .and_then(|length| MbapHeader::try_new(transaction_id, unit_id, length))
        .map(|header| zerocopy::transmute!(header))
        .ok_or(EncodeError::PduTooLong { length })
}

/// Writes a frame to the start of `output` and returns its size.
///
/// A buffer of [`MAX_TCP_ADU_SIZE`](rusty_modbus_types::MAX_TCP_ADU_SIZE) bytes
/// holds every frame.
///
/// # Errors
///
/// Returns [`EncodeError`] when the PDU is empty or too long, or `output` is too
/// small. Nothing is written then.
pub fn encode(
    transaction_id: u16,
    unit_id: u8,
    pdu: &[u8],
    output: &mut [u8],
) -> Result<usize, EncodeError> {
    let header = header(transaction_id, unit_id, pdu)?;
    let len = MBAP_HEADER_LEN + pdu.len();
    let Some(frame) = output.get_mut(..len) else {
        return Err(EncodeError::BufferTooSmall { needed: len });
    };
    let (head, body) = frame.split_at_mut(MBAP_HEADER_LEN);
    head.copy_from_slice(&header);
    body.copy_from_slice(pdu);
    Ok(len)
}

/// Why a header is not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeaderError {
    /// The protocol identifier is not 0.
    InvalidProtocolId(u16),
    /// The length field is below 2, which leaves no function code.
    LengthTooShort(u16),
    /// The length field is above 254, the unit identifier and the longest PDU.
    LengthTooLong(u16),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProtocolId(id) => write!(f, "MBAP protocol identifier {id:#06X}, not 0"),
            Self::LengthTooShort(length) => write!(f, "MBAP length {length} is below 2"),
            Self::LengthTooLong(length) => write!(f, "MBAP length {length} is above 254"),
        }
    }
}

impl core::error::Error for HeaderError {}

/// Why a PDU cannot be sent as an MBAP frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The PDU has no function code.
    EmptyPdu,
    /// The PDU has more than 253 bytes.
    PduTooLong {
        /// The size of the PDU.
        length: usize,
    },
    /// The output buffer cannot hold the frame.
    BufferTooSmall {
        /// The size of the frame.
        needed: usize,
    },
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPdu => f.write_str("PDU is empty"),
            Self::PduTooLong { length } => write!(f, "PDU of {length} bytes is above 253"),
            Self::BufferTooSmall { needed } => write!(f, "frame needs {needed} bytes"),
        }
    }
}

impl core::error::Error for EncodeError {}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use rusty_modbus_types::MAX_TCP_ADU_SIZE;

    use super::*;

    /// Unit 0x11 answers a read of one register in transaction 0x1501.
    const FRAME: [u8; 11] = [0x15, 0x01, 0, 0, 0, 5, 0x11, 0x03, 0x02, 0x12, 0x34];

    #[test]
    fn a_frame_is_found_at_its_last_byte_and_not_before() {
        for len in 0..FRAME.len() {
            let Ok(Found::Incomplete { missing }) = find_frame(&FRAME[..len]) else {
                panic!("{len} bytes are not a frame");
            };
            let known = if len < 7 { 7 } else { FRAME.len() };
            assert_eq!(missing, known - len);
        }

        let Ok(Found::Frame(frame)) = find_frame(&FRAME) else {
            panic!("the frame is complete");
        };
        assert_eq!(frame.header.transaction_id.get(), 0x1501);
        assert_eq!(frame.header.unit_id, 0x11);
        assert_eq!(frame.header.adu_length(), FRAME.len());
        assert_eq!(frame.pdu, &FRAME[7..]);
    }

    #[test]
    fn bytes_after_the_frame_are_left_alone() {
        let mut input = [0xEE; 20];
        input[..FRAME.len()].copy_from_slice(&FRAME);

        let Ok(Found::Frame(frame)) = find_frame(&input) else {
            panic!("the frame is complete");
        };
        assert_eq!(frame.pdu, &FRAME[7..]);
    }

    #[test]
    fn a_bad_header_is_an_error_before_the_body_arrives() {
        let cases = [
            ([0, 1, 0, 1, 0, 2, 1], HeaderError::InvalidProtocolId(1)),
            ([0, 1, 0, 0, 0, 0, 1], HeaderError::LengthTooShort(0)),
            ([0, 1, 0, 0, 0, 1, 1], HeaderError::LengthTooShort(1)),
            ([0, 1, 0, 0, 0, 255, 1], HeaderError::LengthTooLong(255)),
            (
                [0, 1, 0, 0, 255, 255, 1],
                HeaderError::LengthTooLong(0xFFFF),
            ),
        ];
        for (header, error) in cases {
            assert_eq!(find_frame(&header).unwrap_err(), error);
        }
    }

    #[test]
    fn encoding_writes_the_header_and_the_pdu() {
        let mut output = [0xEE; MAX_TCP_ADU_SIZE];

        let pdu = &FRAME[7..];
        assert_eq!(header(0x1501, 0x11, pdu).unwrap(), FRAME[..7]);
        assert_eq!(encode(0x1501, 0x11, pdu, &mut output), Ok(FRAME.len()));
        assert_eq!(output[..FRAME.len()], FRAME);
        assert_eq!(output[FRAME.len()], 0xEE);
    }

    #[test]
    fn the_longest_frame_fills_the_buffer() {
        let pdu = [0x41; MAX_PDU_SIZE];
        let mut output = [0; MAX_TCP_ADU_SIZE];

        assert_eq!(encode(1, 1, &pdu, &mut output), Ok(MAX_TCP_ADU_SIZE));
        assert!(matches!(find_frame(&output), Ok(Found::Frame(frame)) if frame.pdu == pdu));
    }

    #[test]
    fn encoding_refuses_before_it_writes() {
        let mut output = [0xEE; MAX_TCP_ADU_SIZE + 1];
        // 65,536 is 0 in the 16 bits of the length field.
        for (length, error) in [
            (0, EncodeError::EmptyPdu),
            (254, EncodeError::PduTooLong { length: 254 }),
            (65_536, EncodeError::PduTooLong { length: 65_536 }),
        ] {
            let pdu = vec![0x41; length];
            assert_eq!(header(1, 1, &pdu), Err(error));
            assert_eq!(encode(1, 1, &pdu, &mut output), Err(error));
        }

        assert_eq!(
            encode(1, 1, &[0x07], &mut output[..7]),
            Err(EncodeError::BufferTooSmall { needed: 8 })
        );
        assert_eq!(output, [0xEE; MAX_TCP_ADU_SIZE + 1]);
    }
}
