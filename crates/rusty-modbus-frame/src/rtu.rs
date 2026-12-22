//! RTU serial codec for Modbus framing.
//!
//! Frame boundaries on serial are determined by inter-character silence
//! (3.5 character times), which is handled by the transport layer.
//! This codec validates the CRC-16 and extracts the PDU from a complete frame.

use bytes::BytesMut;
use rusty_modbus_core::crc::crc16;
use rusty_modbus_core::rtu::{self, AduError};
use rusty_modbus_types::{MAX_PDU_SIZE, RTU_CRC_LEN};
use tokio_util::codec::{Decoder, Encoder};

use crate::error::FrameError;
use crate::frame::{Frame, FrameHeader};

/// RTU codec for serial Modbus framing.
///
/// Frame boundaries are determined by inter-character silence (handled by the
/// transport layer). This codec validates CRC and extracts the PDU.
#[derive(Debug, Default)]
pub struct RtuCodec;

impl Decoder for RtuCodec {
    type Item = Frame;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        // The transport delivers complete frames after silence detection, so the
        // whole buffer is one frame.
        match rtu::check_frame(src) {
            Ok(_) => Ok(Some(split_frame(src, src.len()))),
            Err(AduError::TooShort { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl Encoder<Frame> for RtuCodec {
    type Error = FrameError;

    fn encode(&mut self, item: Frame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        append_frame(&item, dst)
    }
}

/// Take a checked ADU off the start of `src` and slice the PDU out of it, with no copy.
pub(crate) fn split_frame(src: &mut BytesMut, adu_len: usize) -> Frame {
    let unit_id = src[0];
    let adu = src.split_to(adu_len).freeze();
    Frame {
        header: FrameHeader::Rtu { unit_id },
        pdu: adu.slice(1..adu_len - RTU_CRC_LEN),
    }
}

/// Encodes `frame` with its CRC at the end of `dst`, which an error leaves as it was.
pub(crate) fn append_frame(frame: &Frame, dst: &mut BytesMut) -> Result<(), FrameError> {
    let length = frame.pdu.len();
    if length == 0 {
        return Err(FrameError::InvalidPduLength { length, minimum: 1 });
    }
    if length > MAX_PDU_SIZE {
        return Err(FrameError::PduLengthOverflow {
            length,
            maximum: MAX_PDU_SIZE,
        });
    }

    let start = dst.len();
    dst.reserve(1 + length + RTU_CRC_LEN);
    dst.extend_from_slice(&[frame.unit_id()]);
    dst.extend_from_slice(&frame.pdu);
    let crc = crc16(&dst[start..]);
    dst.extend_from_slice(&crc.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusty_modbus_types::MAX_RTU_ADU_SIZE;

    use super::*;

    /// Build a valid RTU frame: [`unit_id`, pdu..., `crc_lo`, `crc_hi`].
    fn make_rtu_frame(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
        let mut buf = vec![unit_id];
        buf.extend_from_slice(pdu);
        let crc = crc16(&buf);
        buf.extend_from_slice(&crc.to_le_bytes());
        buf
    }

    #[test]
    fn decode_valid_frame() {
        let raw = make_rtu_frame(0x01, &[0x03, 0x00, 0x00, 0x00, 0x0A]);
        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuCodec;

        let frame = codec.decode(&mut buf).unwrap().unwrap();
        assert_eq!(frame.unit_id(), 0x01);
        assert_eq!(&frame.pdu[..], &[0x03, 0x00, 0x00, 0x00, 0x0A]);
        assert!(buf.is_empty());
    }

    #[test]
    fn decode_too_short() {
        let mut buf = BytesMut::from(&[0x01, 0x03, 0xCD][..]);
        let mut codec = RtuCodec;

        assert!(codec.decode(&mut buf).unwrap().is_none());
    }

    #[test]
    fn decode_bad_crc() {
        let mut raw = make_rtu_frame(0x01, &[0x03, 0x00]);
        // Corrupt the CRC.
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;

        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::CrcMismatch { .. }));
    }

    #[test]
    fn encode_roundtrip() {
        let original_pdu = vec![0x03, 0x00, 0x00, 0x00, 0x0A];
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 0x01 },
            pdu: bytes::Bytes::from(original_pdu.clone()),
        };

        let mut dst = BytesMut::new();
        let mut codec = RtuCodec;
        codec.encode(frame, &mut dst).unwrap();

        // Decode the encoded frame.
        let decoded = codec.decode(&mut dst).unwrap().unwrap();
        assert_eq!(decoded.unit_id(), 0x01);
        assert_eq!(&decoded.pdu[..], &original_pdu[..]);
    }

    #[test]
    fn encode_appends_and_an_error_leaves_the_buffer_as_it_was() {
        let frame = |pdu: &[u8]| Frame {
            header: FrameHeader::Rtu { unit_id: 1 },
            pdu: bytes::Bytes::copy_from_slice(pdu),
        };
        let mut dst = BytesMut::from(&[0xAA, 0xBB][..]);
        RtuCodec.encode(frame(&[3, 0, 0, 0, 1]), &mut dst).unwrap();
        assert_eq!(dst[..2], [0xAA, 0xBB]);
        assert_eq!(dst[2..], make_rtu_frame(1, &[3, 0, 0, 0, 1]));

        let before = dst.clone();
        for pdu in [&[][..], &[3; MAX_PDU_SIZE + 1]] {
            assert!(RtuCodec.encode(frame(pdu), &mut dst).is_err());
            assert_eq!(dst, before);
        }
    }

    #[test]
    fn encode_has_the_rules_of_the_core() {
        for pdu_len in 0..=MAX_PDU_SIZE + 2 {
            let pdu = vec![0x41; pdu_len];
            let frame = Frame {
                header: FrameHeader::Rtu { unit_id: 0x11 },
                pdu: bytes::Bytes::from(pdu.clone()),
            };
            let mut appended = BytesMut::new();
            let mut buffer = [0; MAX_RTU_ADU_SIZE + 2];

            let result = append_frame(&frame, &mut appended);
            match rtu::encode(0x11, &pdu, &mut buffer) {
                Ok(len) => {
                    result.unwrap();
                    assert_eq!(appended, buffer[..len]);
                }
                Err(_) => assert!(result.is_err(), "{pdu_len} bytes"),
            }
        }
    }

    #[test]
    fn encode_rejects_empty_pdu() {
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 0x01 },
            pdu: bytes::Bytes::new(),
        };

        let mut dst = BytesMut::new();
        let mut codec = RtuCodec;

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
        let mut codec = RtuCodec;

        let err = codec.encode(frame, &mut dst).unwrap_err();
        assert!(matches!(err, FrameError::PduLengthOverflow { .. }));
    }

    #[test]
    fn decode_rejects_oversized_frame_even_with_valid_crc() {
        let raw = make_rtu_frame(0x01, &vec![0x03; MAX_PDU_SIZE + 1]);
        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = RtuCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::PduLengthOverflow { .. }));
    }
}
