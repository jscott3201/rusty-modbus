//! MBAP framing, for Modbus over TCP and TLS.
//!
//! Every frame starts with a 7-byte header whose length field gives the size of
//! the rest, so a stream is cut into frames by reading headers alone.

use core::fmt;

use rusty_modbus_types::{MAX_PDU_SIZE, MBAP_HEADER_LEN, MODBUS_PROTOCOL_ID, MbapHeader};
use zerocopy::{FromBytes, IntoBytes};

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
/// Returns [`MbapError`] as soon as the header is there and is not valid. The
/// stream then has no known frame boundary, so the connection must be closed.
#[inline] // The codecs call it for every frame, from another crate.
pub fn find_frame(input: &[u8]) -> Result<Found<'_>, MbapError> {
    let Ok((header, rest)) = MbapHeader::read_from_prefix(input) else {
        return Ok(Found::Incomplete {
            missing: MBAP_HEADER_LEN - input.len(),
        });
    };
    check_protocol(header)?;
    check_length(header.length.get())?;

    let pdu_len = usize::from(header.pdu_length());
    Ok(match rest.get(..pdu_len) {
        Some(pdu) => Found::Frame(Frame { header, pdu }),
        None => Found::Incomplete {
            missing: pdu_len - rest.len(),
        },
    })
}

/// Writes a frame to the start of `output` and returns its size.
///
/// A buffer of [`MAX_TCP_ADU_SIZE`](rusty_modbus_types::MAX_TCP_ADU_SIZE) bytes
/// holds every frame.
///
/// # Errors
///
/// Returns [`MbapError`] when the PDU is empty or too long, the header is not
/// valid or does not state the size of this PDU, or `output` is too small.
/// Nothing is written then.
#[inline] // As for `find_frame`.
pub fn encode(header: MbapHeader, pdu: &[u8], output: &mut [u8]) -> Result<usize, MbapError> {
    check_protocol(header)?;
    let actual = u16::try_from(pdu.len() + 1).unwrap_or(u16::MAX);
    check_length(actual)?;
    let declared = header.length.get();
    check_length(declared)?;
    if declared != actual {
        return Err(MbapError::LengthMismatch { declared, actual });
    }

    let len = MBAP_HEADER_LEN + pdu.len();
    let Some(frame) = output.get_mut(..len) else {
        return Err(MbapError::BufferTooSmall { needed: len });
    };
    let (head, body) = frame.split_at_mut(MBAP_HEADER_LEN);
    head.copy_from_slice(header.as_bytes());
    body.copy_from_slice(pdu);
    Ok(len)
}

fn check_protocol(header: MbapHeader) -> Result<(), MbapError> {
    match header.protocol_id.get() {
        MODBUS_PROTOCOL_ID => Ok(()),
        other => Err(MbapError::InvalidProtocolId(other)),
    }
}

fn check_length(length: u16) -> Result<(), MbapError> {
    if length < MIN_LENGTH {
        return Err(MbapError::LengthTooShort(length));
    }
    if length > MAX_LENGTH {
        return Err(MbapError::LengthTooLong(length));
    }
    Ok(())
}

/// Why bytes are not an MBAP frame, or cannot be made into one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MbapError {
    /// The protocol identifier is not 0.
    InvalidProtocolId(u16),
    /// The length field is below 2, which leaves no function code.
    LengthTooShort(u16),
    /// The length field is above 254, the unit identifier and the longest PDU.
    LengthTooLong(u16),
    /// The header to encode states another size than its PDU has.
    LengthMismatch {
        /// The length field in the header.
        declared: u16,
        /// The length field that the PDU calls for.
        actual: u16,
    },
    /// The output buffer cannot hold the frame.
    BufferTooSmall {
        /// The size of the frame.
        needed: usize,
    },
}

impl fmt::Display for MbapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProtocolId(id) => write!(f, "MBAP protocol identifier {id:#06X}, not 0"),
            Self::LengthTooShort(length) => write!(f, "MBAP length {length} is below 2"),
            Self::LengthTooLong(length) => write!(f, "MBAP length {length} is above 254"),
            Self::LengthMismatch { declared, actual } => {
                write!(f, "MBAP length {declared} for a PDU that needs {actual}")
            }
            Self::BufferTooSmall { needed } => write!(f, "frame needs {needed} bytes"),
        }
    }
}

impl core::error::Error for MbapError {}

#[cfg(test)]
mod tests {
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
            ([0, 1, 0, 1, 0, 2, 1], MbapError::InvalidProtocolId(1)),
            ([0, 1, 0, 0, 0, 0, 1], MbapError::LengthTooShort(0)),
            ([0, 1, 0, 0, 0, 1, 1], MbapError::LengthTooShort(1)),
            ([0, 1, 0, 0, 0, 255, 1], MbapError::LengthTooLong(255)),
            ([0, 1, 0, 0, 255, 255, 1], MbapError::LengthTooLong(0xFFFF)),
        ];
        for (header, error) in cases {
            assert_eq!(find_frame(&header).unwrap_err(), error);
        }
    }

    #[test]
    fn encoding_writes_the_header_and_the_pdu() {
        let mut output = [0xEE; MAX_TCP_ADU_SIZE];
        let header = MbapHeader::new(0x1501, 0x11, 4);

        assert_eq!(encode(header, &FRAME[7..], &mut output), Ok(FRAME.len()));
        assert_eq!(output[..FRAME.len()], FRAME);
        assert_eq!(output[FRAME.len()], 0xEE);
    }

    #[test]
    fn the_longest_frame_fills_the_buffer() {
        let pdu = [0x41; MAX_PDU_SIZE];
        let mut output = [0; MAX_TCP_ADU_SIZE];

        let len = encode(MbapHeader::new(1, 1, 253), &pdu, &mut output);
        assert_eq!(len, Ok(MAX_TCP_ADU_SIZE));
        assert!(matches!(find_frame(&output), Ok(Found::Frame(frame)) if frame.pdu == pdu));
    }

    #[test]
    fn encoding_refuses_before_it_writes() {
        let mut output = [0xEE; MAX_TCP_ADU_SIZE];
        let mut foreign = MbapHeader::new(1, 1, 1);
        foreign.protocol_id.set(7);
        let cases: [(MbapHeader, &[u8], MbapError); 5] = [
            (foreign, &[0x07], MbapError::InvalidProtocolId(7)),
            (MbapHeader::new(1, 1, 0), &[], MbapError::LengthTooShort(1)),
            (
                MbapHeader::new(1, 1, 253),
                &[0x41; MAX_PDU_SIZE + 1],
                MbapError::LengthTooLong(255),
            ),
            (
                MbapHeader::new(1, 1, 2),
                &[0x07],
                MbapError::LengthMismatch {
                    declared: 3,
                    actual: 2,
                },
            ),
            (
                MbapHeader::new(1, 1, 0),
                &[0x07],
                MbapError::LengthTooShort(1),
            ),
        ];
        for (header, pdu, error) in cases {
            assert_eq!(encode(header, pdu, &mut output), Err(error));
        }

        let header = MbapHeader::new(1, 1, 1);
        assert_eq!(
            encode(header, &[0x07], &mut output[..7]),
            Err(MbapError::BufferTooSmall { needed: 8 })
        );
        assert_eq!(output, [0xEE; MAX_TCP_ADU_SIZE]);
    }
}
