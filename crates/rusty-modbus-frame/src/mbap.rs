//! MBAP codec for Modbus/TCP framing.
//!
//! Implements [`tokio_util::codec::Decoder`] and [`tokio_util::codec::Encoder`]
//! over the 7-byte MBAP header defined in the Modbus TCP/IP Implementation Guide.
//! Decoding is zero-copy: the PDU is returned as a frozen [`bytes::Bytes`] handle
//! sliced directly from the read buffer.

use bytes::{Bytes, BytesMut};
use rusty_modbus_core::mbap::{self, Found};
use rusty_modbus_types::{MBAP_HEADER_LEN, MbapHeader};
use tokio_util::codec::{Decoder, Encoder};
use zerocopy::IntoBytes;

use crate::error::FrameError;
use crate::frame::{Frame, FrameHeader};

/// MBAP codec for Modbus/TCP framing.
///
/// Handles the 7-byte MBAP header (transaction ID, protocol ID, length, unit ID)
/// followed by the PDU (function code + data). The decoder validates the protocol
/// identifier and length field before yielding a [`Frame`].
#[derive(Debug, Default)]
pub struct MbapCodec;

impl Decoder for MbapCodec {
    type Item = Frame;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let header = match mbap::find_frame(src)? {
            Found::Frame(frame) => frame.header,
            Found::Incomplete { missing } => {
                src.reserve(missing);
                return Ok(None);
            }
        };

        // Split the ADU off the buffer and slice the PDU out of it, with no copy.
        let adu = src.split_to(header.adu_length()).freeze();
        Ok(Some(Frame {
            header: FrameHeader::Mbap(header),
            pdu: adu.slice(MBAP_HEADER_LEN..),
        }))
    }
}

impl Encoder<Frame> for MbapCodec {
    type Error = FrameError;

    fn encode(&mut self, frame: Frame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let header = match frame.header {
            FrameHeader::Mbap(h) => h,
            FrameHeader::Rtu { .. } => {
                return Err(FrameError::InvalidProtocolId(0xFFFF));
            }
        };
        append_frame(header, &frame.pdu, dst)
    }
}

/// Convenience [`Encoder`] implementation for `(MbapHeader, Bytes)` tuples.
///
/// This allows callers to encode a header and PDU without constructing a full [`Frame`].
impl Encoder<(MbapHeader, Bytes)> for MbapCodec {
    type Error = FrameError;

    fn encode(&mut self, item: (MbapHeader, Bytes), dst: &mut BytesMut) -> Result<(), Self::Error> {
        let (header, pdu) = item;
        append_frame(header, &pdu, dst)
    }
}

/// Encodes a frame at the end of `dst`, which an error leaves as it was.
fn append_frame(header: MbapHeader, pdu: &[u8], dst: &mut BytesMut) -> Result<(), FrameError> {
    let expected = mbap::header(header.transaction_id.get(), header.unit_id, pdu)?;
    if header.as_bytes() != expected {
        // The protocol or the length is wrong, and may be so for any PDU.
        mbap::find_frame(header.as_bytes())?;
        return Err(FrameError::LengthMismatch {
            declared: header.length.get(),
            actual: u16::from_be_bytes([expected[4], expected[5]]),
        });
    }

    dst.reserve(MBAP_HEADER_LEN + pdu.len());
    dst.extend_from_slice(&expected);
    dst.extend_from_slice(pdu);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_modbus_types::MAX_PDU_SIZE;
    use zerocopy::network_endian::U16;

    /// Build a valid MBAP frame: 7-byte header + PDU bytes.
    fn build_frame(txn_id: u16, unit_id: u8, pdu: &[u8]) -> Vec<u8> {
        let header = MbapHeader::new(txn_id, unit_id, u16::try_from(pdu.len()).unwrap());
        let mut buf = Vec::with_capacity(MBAP_HEADER_LEN + pdu.len());
        buf.extend_from_slice(header.as_bytes());
        buf.extend_from_slice(pdu);
        buf
    }

    #[test]
    fn decode_valid_frame() {
        let pdu = [0x03, 0x00, 0x00, 0x00, 0x0A]; // FC 0x03, start 0, qty 10
        let raw = build_frame(1, 0xFF, &pdu);

        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = MbapCodec;

        let frame = codec
            .decode(&mut buf)
            .unwrap()
            .expect("should decode a frame");
        assert_eq!(frame.unit_id(), 0xFF);
        assert_eq!(frame.pdu.as_ref(), &pdu);
        assert!(buf.is_empty(), "buffer should be fully consumed");
    }

    #[test]
    fn decode_returns_none_on_partial_header() {
        let mut buf = BytesMut::from(&[0x00, 0x01, 0x00, 0x00][..]);
        let mut codec = MbapCodec;

        assert!(codec.decode(&mut buf).unwrap().is_none());
    }

    #[test]
    fn decode_returns_none_on_partial_body() {
        let pdu = [0x03, 0x00, 0x00, 0x00, 0x0A];
        let raw = build_frame(1, 1, &pdu);

        // Truncate 2 bytes from the end.
        let mut buf = BytesMut::from(&raw[..raw.len() - 2]);
        let mut codec = MbapCodec;

        assert!(codec.decode(&mut buf).unwrap().is_none());
    }

    #[test]
    fn decode_invalid_protocol_id() {
        let mut raw = build_frame(1, 1, &[0x03]);
        // Corrupt protocol ID to 0x0001.
        raw[2] = 0x00;
        raw[3] = 0x01;

        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = MbapCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::InvalidProtocolId(1)));
    }

    #[test]
    fn decode_length_overflow() {
        let mut raw = build_frame(1, 1, &[0x03]);
        // Set length field to MAX_PDU_SIZE + 2 = 255 (exceeds limit of 254).
        let overflow_len = u16::try_from(MAX_PDU_SIZE).unwrap() + 2;
        raw[4] = (overflow_len >> 8) as u8;
        raw[5] = (overflow_len & 0xFF) as u8;

        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = MbapCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::LengthOverflow(_)));
    }

    #[test]
    fn decode_multiple_frames() {
        let pdu1 = [0x03, 0x01];
        let pdu2 = [0x06, 0x02, 0x03];
        let mut raw = build_frame(1, 1, &pdu1);
        raw.extend_from_slice(&build_frame(2, 2, &pdu2));

        let mut buf = BytesMut::from(&raw[..]);
        let mut codec = MbapCodec;

        let f1 = codec.decode(&mut buf).unwrap().expect("frame 1");
        assert_eq!(f1.unit_id(), 1);
        assert_eq!(f1.pdu.as_ref(), &pdu1);

        let f2 = codec.decode(&mut buf).unwrap().expect("frame 2");
        assert_eq!(f2.unit_id(), 2);
        assert_eq!(f2.pdu.as_ref(), &pdu2);

        assert!(buf.is_empty());
    }

    #[test]
    fn encode_roundtrip() {
        let pdu = Bytes::from_static(&[0x03, 0x00, 0x00, 0x00, 0x0A]);
        let header = MbapHeader::new(42, 0xFF, u16::try_from(pdu.len()).unwrap());
        let frame = Frame {
            header: FrameHeader::Mbap(header),
            pdu: pdu.clone(),
        };

        let mut buf = BytesMut::new();
        let mut codec = MbapCodec;
        codec.encode(frame, &mut buf).unwrap();

        // Decode it back.
        let decoded = codec.decode(&mut buf).unwrap().expect("should decode");
        assert_eq!(decoded.unit_id(), 0xFF);
        assert_eq!(decoded.pdu.as_ref(), &pdu[..]);

        match decoded.header {
            FrameHeader::Mbap(h) => {
                assert_eq!(h.transaction_id.get(), 42);
            }
            FrameHeader::Rtu { .. } => panic!("expected MBAP header"),
        }
    }

    #[test]
    fn encode_tuple_form() {
        let pdu = Bytes::from_static(&[0x01, 0x00, 0x0A, 0x00, 0x0D]);
        let header = MbapHeader::new(7, 1, u16::try_from(pdu.len()).unwrap());

        let mut buf = BytesMut::new();
        let mut codec = MbapCodec;
        codec.encode((header, pdu.clone()), &mut buf).unwrap();

        // Decode it back.
        let decoded = codec.decode(&mut buf).unwrap().expect("should decode");
        assert_eq!(decoded.unit_id(), 1);
        assert_eq!(decoded.pdu.as_ref(), &pdu[..]);
    }

    #[test]
    fn encode_rtu_frame_errors() {
        let frame = Frame {
            header: FrameHeader::Rtu { unit_id: 1 },
            pdu: Bytes::from_static(&[0x03]),
        };

        let mut buf = BytesMut::new();
        let mut codec = MbapCodec;
        assert!(codec.encode(frame, &mut buf).is_err());
    }

    #[test]
    fn decode_rejects_zero_length_pdu() {
        // length = 1 means unit_id only, leaving no function-code byte.
        let header = MbapHeader {
            transaction_id: U16::new(0),
            protocol_id: U16::new(0),
            length: U16::new(1),
            unit_id: 1,
        };
        let mut buf = BytesMut::from(header.as_bytes());
        let mut codec = MbapCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::InvalidLength { .. }));
    }

    #[test]
    fn decode_length_zero_returns_error() {
        // length = 0 is invalid: even the unit_id byte wouldn't fit.
        let header = MbapHeader {
            transaction_id: U16::new(0),
            protocol_id: U16::new(0),
            length: U16::new(0),
            unit_id: 1,
        };
        let mut buf = BytesMut::from(header.as_bytes());
        let mut codec = MbapCodec;

        let err = codec.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::InvalidLength { .. }));
    }

    #[test]
    fn encode_appends_and_an_error_leaves_the_buffer_as_it_was() {
        let mut dst = BytesMut::from(&[0xAA, 0xBB][..]);
        let pdu = Bytes::from_static(&[3, 0, 0, 0, 1]);
        MbapCodec
            .encode((MbapHeader::new(7, 1, 5), pdu.clone()), &mut dst)
            .unwrap();
        assert_eq!(dst[..2], [0xAA, 0xBB]);
        assert_eq!(dst[2..], build_frame(7, 1, &pdu));

        let before = dst.clone();
        let too_long = Bytes::from(vec![3; MAX_PDU_SIZE + 1]);
        for (stated, pdu) in [(6, pdu), (0, Bytes::new()), (5, too_long)] {
            let item = (MbapHeader::new(7, 1, stated), pdu);
            assert!(MbapCodec.encode(item, &mut dst).is_err());
            assert_eq!(dst, before);
        }
    }

    #[test]
    fn encode_says_what_is_wrong_with_the_header_or_the_pdu() {
        let encode = |protocol_id: u16, length: u16, pdu_len: usize| {
            let header = MbapHeader {
                transaction_id: U16::new(7),
                protocol_id: U16::new(protocol_id),
                length: U16::new(length),
                unit_id: 1,
            };
            let error = MbapCodec
                .encode(
                    (header, Bytes::from(vec![3; pdu_len])),
                    &mut BytesMut::new(),
                )
                .unwrap_err();
            format!("{error:?}")
        };

        for ((protocol_id, length, pdu_len), expected) in [
            ((1, 6, 5), "InvalidProtocolId(1)"),
            ((0, 1, 0), "InvalidLength { declared: 1, minimum: 2 }"),
            ((0, 255, 254), "LengthOverflow(254)"),
            // With a wrong protocol as well, the size is what the error names.
            ((1, 255, 254), "LengthOverflow(254)"),
            ((0, 1, 65_536), "LengthOverflow(65535)"),
            ((0, 0, 5), "InvalidLength { declared: 0, minimum: 2 }"),
            ((0, 1, 5), "InvalidLength { declared: 1, minimum: 2 }"),
            ((0, 255, 5), "LengthOverflow(255)"),
            ((0, 2, 5), "LengthMismatch { declared: 2, actual: 6 }"),
            ((0, 254, 5), "LengthMismatch { declared: 254, actual: 6 }"),
        ] {
            assert_eq!(encode(protocol_id, length, pdu_len), expected);
        }
    }

    #[test]
    fn encode_rejects_zero_length_pdu() {
        let frame = Frame {
            header: FrameHeader::Mbap(MbapHeader::new(1, 1, 0)),
            pdu: Bytes::new(),
        };

        let mut buf = BytesMut::new();
        let mut codec = MbapCodec;

        let err = codec.encode(frame, &mut buf).unwrap_err();
        assert!(matches!(err, FrameError::InvalidLength { .. }));
    }

    #[test]
    fn encode_rejects_length_mismatch() {
        let pdu = Bytes::from_static(&[0x03, 0x00, 0x00, 0x00, 0x01]);
        let header = MbapHeader::new(1, 1, 3);
        let frame = Frame {
            header: FrameHeader::Mbap(header),
            pdu,
        };

        let mut buf = BytesMut::new();
        let mut codec = MbapCodec;

        let err = codec.encode(frame, &mut buf).unwrap_err();
        assert!(matches!(
            err,
            FrameError::LengthMismatch {
                declared: 4,
                actual: 6
            }
        ));
    }
}
