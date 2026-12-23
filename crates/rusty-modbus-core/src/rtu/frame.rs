//! Whole RTU frames: unit identifier, PDU and CRC.

use core::fmt;

use rusty_modbus_types::{MAX_PDU_SIZE, MAX_RTU_ADU_SIZE, RTU_CRC_LEN};

use crate::crc::crc16;

/// Shortest frame: unit identifier, function code and CRC.
const MIN_ADU_SIZE: usize = 2 + RTU_CRC_LEN;

/// A frame whose length and CRC are right. The PDU borrows from the input.
///
/// The CRC does not say that the PDU makes sense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The unit that the request is for, or that the answer is from.
    pub unit_id: u8,
    /// The function code and its data, 1 to 253 bytes.
    pub pdu: &'a [u8],
}

/// Checks that `adu` is exactly one frame.
///
/// # Errors
///
/// Returns [`AduError`] when the length is not 4 to 256 bytes or the CRC is
/// wrong.
pub fn check_frame(adu: &[u8]) -> Result<Frame<'_>, AduError> {
    let length = adu.len();
    if length > MAX_RTU_ADU_SIZE {
        return Err(AduError::TooLong { length });
    }
    let (body, &crc) = match adu.split_last_chunk::<RTU_CRC_LEN>() {
        Some(parts) if length >= MIN_ADU_SIZE => parts,
        _ => return Err(AduError::TooShort { length }),
    };

    let expected = crc16(body);
    let actual = u16::from_le_bytes(crc);
    if expected != actual {
        return Err(AduError::CrcMismatch { expected, actual });
    }
    Ok(Frame {
        unit_id: body[0],
        pdu: &body[1..],
    })
}

/// Writes a frame to the start of `output`, CRC included, and returns its size.
///
/// A buffer of [`MAX_RTU_ADU_SIZE`] bytes holds every frame.
///
/// # Errors
///
/// Returns [`EncodeError`] when the PDU is empty or too long, or `output` is too
/// small. Nothing is written then.
pub fn encode(unit_id: u8, pdu: &[u8], output: &mut [u8]) -> Result<usize, EncodeError> {
    let (body, crc) = split_frame(pdu.len(), output)?;
    body[1..].copy_from_slice(pdu);
    Ok(finish(unit_id, body, crc))
}

/// Writes a frame around a PDU that is already in it, and returns its size.
///
/// The PDU is `frame[1..][..pdu_len]`. The unit identifier goes before it and the CRC
/// after it, so the PDU needs no buffer of its own. [`encode`] copies the PDU instead.
///
/// # Errors
///
/// Returns [`EncodeError`] when `pdu_len` is 0 or above 253, or `frame` is too small.
/// Nothing is written then.
pub fn encode_in_place(
    unit_id: u8,
    pdu_len: usize,
    frame: &mut [u8],
) -> Result<usize, EncodeError> {
    let (body, crc) = split_frame(pdu_len, frame)?;
    Ok(finish(unit_id, body, crc))
}

/// The place of the unit identifier and the PDU, and that of the CRC.
fn split_frame(pdu_len: usize, output: &mut [u8]) -> Result<(&mut [u8], &mut [u8]), EncodeError> {
    if pdu_len == 0 {
        return Err(EncodeError::EmptyPdu);
    }
    if pdu_len > MAX_PDU_SIZE {
        return Err(EncodeError::PduTooLong { length: pdu_len });
    }
    let body_len = 1 + pdu_len;
    let needed = body_len + RTU_CRC_LEN;
    let frame = output
        .get_mut(..needed)
        .ok_or(EncodeError::BufferTooSmall { needed })?;
    Ok(frame.split_at_mut(body_len))
}

/// Writes the unit identifier and the CRC, and returns the size of the frame.
fn finish(unit_id: u8, body: &mut [u8], crc: &mut [u8]) -> usize {
    body[0] = unit_id;
    crc.copy_from_slice(&crc16(body).to_le_bytes());
    body.len() + crc.len()
}

/// Why bytes are not one RTU frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AduError {
    /// Fewer than 4 bytes.
    TooShort {
        /// The number of bytes.
        length: usize,
    },
    /// More than 256 bytes.
    TooLong {
        /// The number of bytes.
        length: usize,
    },
    /// The last two bytes are not the CRC of the others.
    CrcMismatch {
        /// The CRC of the bytes.
        expected: u16,
        /// The CRC in the frame.
        actual: u16,
    },
}

impl fmt::Display for AduError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { length } => write!(f, "RTU frame of {length} bytes is below 4"),
            Self::TooLong { length } => write!(f, "RTU frame of {length} bytes is above 256"),
            Self::CrcMismatch { expected, actual } => {
                write!(
                    f,
                    "CRC mismatch: expected {expected:#06X}, got {actual:#06X}"
                )
            }
        }
    }
}

impl core::error::Error for AduError {}

/// Why a PDU cannot be sent as an RTU frame.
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
    use super::*;

    /// Unit 1 is asked for ten registers from address 0.
    const FRAME: [u8; 8] = [0x01, 0x03, 0x00, 0x00, 0x00, 0x0A, 0xC5, 0xCD];

    #[test]
    fn encoding_and_checking_agree_with_the_known_frame() {
        let mut output = [0xEE; MAX_RTU_ADU_SIZE];

        assert_eq!(encode(1, &FRAME[1..6], &mut output), Ok(FRAME.len()));
        assert_eq!(output[..FRAME.len()], FRAME);
        assert_eq!(output[FRAME.len()], 0xEE);
        assert_eq!(
            check_frame(&FRAME),
            Ok(Frame {
                unit_id: 1,
                pdu: &FRAME[1..6]
            })
        );
    }

    #[test]
    fn every_flipped_bit_is_a_crc_mismatch() {
        for index in 0..FRAME.len() * 8 {
            let mut frame = FRAME;
            frame[index / 8] ^= 1 << (index % 8);
            assert!(matches!(
                check_frame(&frame),
                Err(AduError::CrcMismatch { .. })
            ));
        }
        assert_eq!(
            check_frame(&[1, 3, 0, 0, 0, 0x0A, 0, 0]),
            Err(AduError::CrcMismatch {
                expected: 0xCDC5,
                actual: 0
            })
        );
    }

    #[test]
    fn only_4_to_256_bytes_are_a_frame() {
        let mut output = [0; MAX_RTU_ADU_SIZE + 1];
        for pdu_len in [1, MAX_PDU_SIZE] {
            let len = encode(1, &[0x41; MAX_PDU_SIZE][..pdu_len], &mut output).unwrap();
            assert_eq!(len, pdu_len + 3);
            assert_eq!(check_frame(&output[..len]).unwrap().pdu.len(), pdu_len);
        }

        // The CRC of nothing is 0xFFFF, and `01` has the CRC 0x807E.
        for short in [&[][..], &[0x01], &[0xFF, 0xFF], &[0x01, 0x7E, 0x80]] {
            assert_eq!(
                check_frame(short),
                Err(AduError::TooShort {
                    length: short.len()
                })
            );
        }
        assert_eq!(check_frame(&output), Err(AduError::TooLong { length: 257 }));
    }

    #[test]
    fn a_frame_can_be_finished_around_its_pdu() {
        let mut output = [0xEE; MAX_RTU_ADU_SIZE + 1];
        for pdu_len in [1, 5, MAX_PDU_SIZE] {
            output.fill(0xEE);
            output[1..=pdu_len].fill(0x41);
            assert_eq!(encode_in_place(1, pdu_len, &mut output), Ok(pdu_len + 3));

            let (frame, rest) = output.split_at(pdu_len + 3);
            assert_eq!(
                check_frame(frame),
                Ok(Frame {
                    unit_id: 1,
                    pdu: &[0x41; MAX_PDU_SIZE][..pdu_len]
                })
            );
            assert!(rest.iter().all(|byte| *byte == 0xEE));
        }

        // The known frame, in a buffer that it fills.
        let mut output = [0; FRAME.len()];
        output[1..6].copy_from_slice(&FRAME[1..6]);
        assert_eq!(encode_in_place(1, 5, &mut output), Ok(FRAME.len()));
        assert_eq!(output, FRAME);
    }

    #[test]
    fn encoding_refuses_before_it_writes() {
        let mut output = [0xEE; MAX_RTU_ADU_SIZE + 1];
        assert_eq!(encode(1, &[], &mut output), Err(EncodeError::EmptyPdu));
        assert_eq!(
            encode(1, &[0x41; MAX_PDU_SIZE + 1], &mut output),
            Err(EncodeError::PduTooLong { length: 254 })
        );
        assert_eq!(
            encode(1, &FRAME[1..6], &mut output[..7]),
            Err(EncodeError::BufferTooSmall { needed: 8 })
        );
        assert_eq!(
            encode_in_place(1, 0, &mut output),
            Err(EncodeError::EmptyPdu)
        );
        for length in [MAX_PDU_SIZE + 1, usize::MAX] {
            assert_eq!(
                encode_in_place(1, length, &mut output),
                Err(EncodeError::PduTooLong { length })
            );
        }
        assert_eq!(
            encode_in_place(1, 5, &mut output[..7]),
            Err(EncodeError::BufferTooSmall { needed: 8 })
        );
        assert_eq!(output, [0xEE; MAX_RTU_ADU_SIZE + 1]);
    }
}
