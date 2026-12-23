//! What a feature of the facade must reach. `scripts/ci-features.sh` builds this with each
//! feature on its own, where a feature that another crate turns on cannot hide a gap.

/// The codecs of `frame` for RTU have a feature of their own there.
#[cfg(feature = "rtu")]
#[test]
fn rtu_has_its_codecs() {
    use rusty_modbus::frame::{FrameError, rtu, rtu_tcp::RtuOverTcpCodec};
    use rusty_modbus::protocol::rtu::PendingRequest;

    let request = PendingRequest::new(1, &[0x03, 0, 0, 0, 1]);
    let answer = rtu::decode_response(&mut bytes::BytesMut::new(), Some(&request));
    assert!(matches!(answer, Ok::<_, FrameError>(None)));
    let _: Option<RtuOverTcpCodec> = None;
}
