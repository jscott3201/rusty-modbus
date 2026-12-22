//! RTU-over-TCP codec for Modbus framing.
//!
//! Carries RTU frames inside a TCP stream. This project extension is neither
//! Modbus/TCP nor physical RTU. TCP does not keep frame boundaries, so the codec
//! finds the length of each frame from its function code and counts, with
//! [`request_length`] or [`response_length`], and checks the CRC once at that
//! length. It never looks for a length at which the CRC happens to match.
//!
//! The codec does not know which request a response answers. A response to FC 0x08
//! sub-function 0x0000 or to a custom function therefore has no length here, and
//! neither has a request with a custom function. They fail with
//! [`FrameError::IndeterminateRtuOverTcpFrameLength`].
//!
//! Any decode error is terminal for the framed connection. The codec does not
//! discard bytes or attempt stream resynchronization after an error.

use bytes::BytesMut;
use rusty_modbus_core::rtu::{check_frame, request_length, response_length};
use tokio_util::codec::{Decoder, Encoder};

use crate::error::FrameError;
use crate::frame::Frame;
use crate::rtu::{append_frame, split_frame};

/// Direction of incoming RTU-over-TCP frames.
///
/// The same function code has different lengths in a request and in its response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtuOverTcpDirection {
    /// Incoming frames are requests.
    Request,
    /// Incoming frames are responses.
    Response,
}

/// RTU-over-TCP codec for incoming frames of one direction.
///
/// Encoding is the same in both directions.
#[derive(Debug, Clone, Copy)]
pub struct RtuOverTcpCodec {
    direction: RtuOverTcpDirection,
}

impl RtuOverTcpCodec {
    /// Create a codec whose incoming frames have this direction.
    #[must_use]
    pub const fn new(direction: RtuOverTcpDirection) -> Self {
        Self { direction }
    }
}

impl Decoder for RtuOverTcpCodec {
    type Item = Frame;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let length = match self.direction {
            RtuOverTcpDirection::Request => request_length(src)?,
            RtuOverTcpDirection::Response => response_length(src, None)?,
        };
        let Some(adu_len) = length.filter(|&len| len <= src.len()) else {
            return Ok(None);
        };

        check_frame(&src[..adu_len])?;
        Ok(Some(split_frame(src, adu_len)))
    }
}

impl Encoder<Frame> for RtuOverTcpCodec {
    type Error = FrameError;

    fn encode(&mut self, item: Frame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        append_frame(&item, dst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameHeader;
    use rusty_modbus_core::crc::crc16;
    use rusty_modbus_core::rtu::check_frame;
    use rusty_modbus_types::{MAX_PDU_SIZE, MAX_RTU_ADU_SIZE};

    /// Minimum RTU frame size: `unit_id`(1) + FC(1) + CRC(2).
    const MIN_RTU_FRAME: usize = 4;

    /// Build a valid RTU frame: [`unit_id`, pdu..., `crc_lo`, `crc_hi`].
    fn make_rtu_frame(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
        let mut buf = vec![unit_id];
        buf.extend_from_slice(pdu);
        let crc = crc16(&buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        buf
    }

    #[test]
    fn decode_single_frame() {
        let raw = make_rtu_frame(0x01, &[0x03, 0x00, 0x00, 0x00, 0x0A]);
        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Request);

        let frame = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(frame.unit_id(), 0x01);
        assert_eq!(&frame.pdu[..], &[0x03, 0x00, 0x00, 0x00, 0x0A]);
        assert!(buf.is_empty());
    }

    #[test]
    fn decode_two_back_to_back_frames() {
        let frame1 = make_rtu_frame(0x01, &[0x03, 0x02, 0x00, 0x64]);
        let frame2 = make_rtu_frame(0x02, &[0x06, 0x00, 0x01, 0x00, 0x03]);

        let mut buf = BytesMut::new();
        buf.extend_from_slice(&frame1);
        buf.extend_from_slice(&frame2);

        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        let f1 = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(f1.unit_id(), 0x01);

        let f2 = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(f2.unit_id(), 0x02);

        assert!(buf.is_empty());
    }

    #[test]
    fn decode_incomplete_returns_none() {
        let raw = make_rtu_frame(0x01, &[0x03, 0x00]);
        // Feed only the first 3 bytes (incomplete).
        let mut buf = BytesMut::from(&raw[..3]);
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        assert!(codec.decode(&mut buf).unwrap().is_none());
    }

    #[test]
    fn decode_partial_then_complete() {
        let raw = make_rtu_frame(0x01, &[0x03, 0x02, 0xAB, 0xCD]);
        let mut buf = BytesMut::new();
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        // Feed partial data.
        buf.extend_from_slice(&raw[..4]);
        assert!(codec.decode(&mut buf).unwrap().is_none());

        // Feed the rest.
        buf.extend_from_slice(&raw[4..]);
        let frame = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(frame.unit_id(), 0x01);
        assert_eq!(&frame.pdu[..], &[0x03, 0x02, 0xAB, 0xCD]);
    }

    #[test]
    fn encode_roundtrip() {
        let original_pdu = vec![0x03, 0x02, 0x00, 0x64];
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 0x01 },
            pdu: bytes::Bytes::from(original_pdu.clone()),
        };

        let mut dst = BytesMut::new();
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);
        codec.encode(frame, &mut dst).unwrap();

        // Decode the encoded frame.
        let decoded = codec.decode(&mut dst).unwrap().unwrap();
        assert_eq!(decoded.unit_id(), 0x01);
        assert_eq!(&decoded.pdu[..], &original_pdu[..]);
    }

    #[test]
    fn encode_rejects_empty_pdu() {
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 0x01 },
            pdu: bytes::Bytes::new(),
        };

        let mut dst = BytesMut::new();
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        let err = codec.encode(frame, &mut dst).unwrap_err();
        assert!(matches!(err, FrameError::InvalidPduLength { .. }));
    }

    #[test]
    fn encode_rejects_oversized_pdu() {
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 0x01 },
            pdu: bytes::Bytes::from(vec![0x03; MAX_PDU_SIZE + 1]),
        };

        let mut dst = BytesMut::new();
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        let err = codec.encode(frame, &mut dst).unwrap_err();
        assert!(matches!(err, FrameError::PduLengthOverflow { .. }));
    }

    #[test]
    fn decode_exception_response() {
        // Exception: unit_id=0x01, FC=0x83 (0x03|0x80), exception_code=0x02
        let raw = make_rtu_frame(0x01, &[0x83, 0x02]);
        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        let frame = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(frame.unit_id(), 0x01);
        assert_eq!(&frame.pdu[..], &[0x83, 0x02]);
    }

    #[test]
    fn overflow_returns_error() {
        // More bytes than any frame has, with no valid CRC at any length.
        let raw = crc_miss_buffer(MAX_RTU_ADU_SIZE + 1);
        assert_terminal(&raw);
        assert_terminal(&[0xAA; MAX_RTU_ADU_SIZE + 1]);
    }

    #[test]
    fn exact_max_len_crc_miss_is_terminal() {
        assert_terminal(&crc_miss_buffer(MAX_RTU_ADU_SIZE));
    }

    #[test]
    fn an_early_crc_valid_prefix_is_not_a_boundary() {
        let raw = frame_with_early_crc_prefix();
        assert!((MIN_RTU_FRAME..raw.len()).any(|len| check_frame(&raw[..len]).is_ok()));
        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        let frame = codec.decode(&mut buf).unwrap().unwrap();

        assert_eq!(&frame.pdu[..], &raw[1..raw.len() - 2]);
        assert!(buf.is_empty());
    }

    #[test]
    fn supported_request_forms_have_one_boundary() {
        let forms: &[&[u8]] = &[
            &[0x01, 0, 0, 0, 1],
            &[0x02, 0, 0, 0, 1],
            &[0x03, 0, 0, 0, 1],
            &[0x04, 0, 0, 0, 1],
            &[0x05, 0, 0, 0xFF, 0],
            &[0x06, 0, 0, 0, 1],
            &[0x07],
            &[0x08, 0, 1, 0, 0],
            &[0x0B],
            &[0x0C],
            &[0x0F, 0, 0, 0, 8, 1, 0],
            &[0x10, 0, 0, 0, 1, 2, 0, 1],
            &[0x11],
            &[0x14, 3, 0xAA, 0xBB, 0xCC],
            &[0x15, 2, 0xAA, 0xBB],
            &[0x16, 0, 1, 0xFF, 0, 0, 1],
            &[0x17, 0, 0, 0, 1, 0, 2, 0, 1, 2, 0, 3],
            &[0x18, 0, 1],
            &[0x2B, 0x0E, 1, 0],
        ];

        for &pdu in forms {
            assert_decodes(RtuOverTcpDirection::Request, pdu);
        }
    }

    #[test]
    fn supported_response_forms_have_one_boundary() {
        let forms: &[&[u8]] = &[
            &[0x01, 1, 0],
            &[0x02, 1, 0],
            &[0x03, 2, 0, 1],
            &[0x04, 2, 0, 1],
            &[0x05, 0, 0, 0xFF, 0],
            &[0x06, 0, 0, 0, 1],
            &[0x07, 0],
            &[0x08, 0, 2, 0, 0],
            &[0x0B, 0, 0, 0, 1],
            &[0x0C, 6, 0, 0, 0, 1, 0, 1],
            &[0x0F, 0, 0, 0, 8],
            &[0x10, 0, 0, 0, 1],
            &[0x11, 2, 0xAA, 0xBB],
            &[0x14, 2, 0xAA, 0xBB],
            &[0x15, 2, 0xAA, 0xBB],
            &[0x16, 0, 1, 0xFF, 0, 0, 1],
            &[0x17, 2, 0, 1],
            &[0x18, 0, 2, 0, 1],
            &[
                0x2B, 0x0E, 1, 1, 0, 0, 2, 0, 3, b'a', b'b', b'c', 1, 1, b'z',
            ],
            &[0x83, 2],
        ];

        for &pdu in forms {
            assert_decodes(RtuOverTcpDirection::Response, pdu);
        }
    }

    #[test]
    fn supports_each_fixed_word_diagnostic_sub_function() {
        let fixed_sub_functions: [u16; 13] = [
            0x0001, 0x0002, 0x0003, 0x000A, 0x000B, 0x000C, 0x000D, 0x000E, 0x000F, 0x0010, 0x0011,
            0x0012, 0x0014,
        ];

        for sub_function in fixed_sub_functions {
            let [high, low] = sub_function.to_be_bytes();
            let pdu = [0x08, high, low, 0x12, 0x34];
            assert_decodes(RtuOverTcpDirection::Request, &pdu);
            assert_decodes(RtuOverTcpDirection::Response, &pdu);
        }
    }

    #[test]
    fn an_exception_to_a_custom_function_has_a_boundary() {
        assert_decodes(RtuOverTcpDirection::Response, &[0xE5, 2]);
    }

    #[test]
    fn fragments_and_leaves_coalesced_frame_buffered() {
        let first = make_rtu_frame(1, &[0x03, 2, 0, 1]);
        let second = make_rtu_frame(2, &[0x07, 0xA5]);
        let mut buf = BytesMut::from(&first[..first.len() - 1]);
        let mut codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Response);

        assert!(codec.decode(&mut buf).unwrap().is_none());
        buf.extend_from_slice(&first[first.len() - 1..]);
        buf.extend_from_slice(&second);

        let decoded_first = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(decoded_first.unit_id(), 1);
        assert_eq!(&buf[..], &second);
        let decoded_second = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(decoded_second.unit_id(), 2);
        assert!(buf.is_empty());
    }

    #[test]
    fn accepts_maximum_adu_and_framing_only_invalid_values() {
        let mut maximum_pdu = vec![0x14, 251];
        maximum_pdu.resize(MAX_PDU_SIZE, 0xA5);
        assert_decodes(RtuOverTcpDirection::Response, &maximum_pdu);

        // Odd FC03 byte counts are semantically invalid but still self-delimiting.
        assert_decodes(RtuOverTcpDirection::Response, &[0x03, 1, 0xAA]);
        // Quantity and byte-count agreement is likewise outside framing.
        assert_decodes(RtuOverTcpDirection::Request, &[0x10, 0, 0, 0, 123, 2, 0, 1]);
    }

    #[test]
    fn rejects_declared_overflow_and_bad_boundary_crc() {
        let mut overflow = BytesMut::from(&[1, 0x14, 252][..]);
        let err = RtuOverTcpCodec::new(RtuOverTcpDirection::Response)
            .decode(&mut overflow)
            .unwrap_err();
        assert!(matches!(
            err,
            FrameError::InvalidRtuOverTcpFrameLength {
                length: 254,
                maximum: MAX_PDU_SIZE
            }
        ));

        let mut u16_overflow = BytesMut::from(&[1, 0x18, 0, 251][..]);
        assert!(matches!(
            RtuOverTcpCodec::new(RtuOverTcpDirection::Response).decode(&mut u16_overflow),
            Err(FrameError::InvalidRtuOverTcpFrameLength { length: 254, .. })
        ));

        let mut mei_overflow = BytesMut::from(&[1, 0x2B, 0x0E, 1, 1, 0, 0, 1, 0, 245][..]);
        assert!(matches!(
            RtuOverTcpCodec::new(RtuOverTcpDirection::Response).decode(&mut mei_overflow),
            Err(FrameError::InvalidRtuOverTcpFrameLength { length: 254, .. })
        ));

        let mut raw = make_rtu_frame(1, &[0x03, 2, 0, 1]);
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        let mut corrupt = BytesMut::from(&raw[..]);
        assert!(matches!(
            RtuOverTcpCodec::new(RtuOverTcpDirection::Response).decode(&mut corrupt),
            Err(FrameError::CrcMismatch { .. })
        ));
    }

    #[test]
    fn rejects_indeterminate_grammar_without_crc_scanning() {
        let cases: &[(RtuOverTcpDirection, &[u8], u8)] = &[
            (RtuOverTcpDirection::Request, &[0x41, 0, 0], 0x41),
            (RtuOverTcpDirection::Response, &[0x41, 0, 0], 0x41),
            (RtuOverTcpDirection::Request, &[0x83, 2], 0x83),
            (RtuOverTcpDirection::Request, &[0x08, 0, 0, 0, 1], 0x08),
            (RtuOverTcpDirection::Response, &[0x08, 0, 4, 0, 0], 0x08),
            (RtuOverTcpDirection::Request, &[0x08, 0, 5, 0, 0], 0x08),
            (RtuOverTcpDirection::Request, &[0x2B, 0x0D, 0, 0], 0x2B),
            (RtuOverTcpDirection::Response, &[0x2B, 0x0D, 0], 0x2B),
        ];

        for &(direction, pdu, function_code) in cases {
            let raw = make_rtu_frame(1, pdu);
            let mut buf = BytesMut::from(&raw[..]);
            assert!(matches!(
                RtuOverTcpCodec::new(direction).decode(&mut buf),
                Err(FrameError::IndeterminateRtuOverTcpFrameLength {
                    function_code: actual
                }) if actual == function_code
            ));
        }
    }

    #[test]
    fn exact_max_bad_crc_is_terminal() {
        let mut pdu = vec![0x14, 251];
        pdu.resize(MAX_PDU_SIZE, 0x5A);
        let mut raw = make_rtu_frame(1, &pdu);
        assert_eq!(raw.len(), MAX_RTU_ADU_SIZE);
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        let mut buf = BytesMut::from(&raw[..]);

        assert!(matches!(
            RtuOverTcpCodec::new(RtuOverTcpDirection::Response).decode(&mut buf),
            Err(FrameError::CrcMismatch { .. })
        ));
    }

    /// Checks that `raw` ends the connection in both directions and stays buffered.
    fn assert_terminal(raw: &[u8]) {
        for direction in [RtuOverTcpDirection::Request, RtuOverTcpDirection::Response] {
            let mut buf = BytesMut::from(raw);
            assert!(RtuOverTcpCodec::new(direction).decode(&mut buf).is_err());
            assert_eq!(&buf[..], raw);
        }
    }

    fn assert_decodes(direction: RtuOverTcpDirection, pdu: &[u8]) {
        let raw = make_rtu_frame(1, pdu);
        let mut buf = BytesMut::from(&raw[..]);
        let frame = RtuOverTcpCodec::new(direction)
            .decode(&mut buf)
            .unwrap()
            .unwrap();
        assert_eq!(&frame.pdu[..], pdu, "form {pdu:02X?}");
        assert!(buf.is_empty());
    }

    fn frame_with_early_crc_prefix() -> Vec<u8> {
        for value in 0..=u16::MAX {
            let [high, low] = value.to_be_bytes();
            let raw = make_rtu_frame(1, &[0x03, 4, high, low, 0x12, 0x34]);
            if (MIN_RTU_FRAME..raw.len()).any(|len| check_frame(&raw[..len]).is_ok()) {
                return raw;
            }
        }
        unreachable!("the bounded search contains an early CRC-valid prefix");
    }

    fn crc_miss_buffer(len: usize) -> Vec<u8> {
        for salt in 0u8..=u8::MAX {
            let candidate: Vec<u8> = (0..len)
                .map(|i| {
                    let byte = u8::try_from(i % 251).expect("modulo 251 fits u8");
                    byte.wrapping_mul(37).wrapping_add(0xA5 ^ salt)
                })
                .collect();
            if (MIN_RTU_FRAME..=len)
                .all(|candidate_len| check_frame(&candidate[..candidate_len]).is_err())
            {
                return candidate;
            }
        }
        unreachable!("salted deterministic buffers should produce a CRC-miss case");
    }
}
