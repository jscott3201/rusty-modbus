//! RTU Transport conformance tests.
//!
//! Verifies RTU configuration and timing against the Modbus serial
//! line specification.

use std::time::Duration;

use rusty_modbus_rtu::config::{
    Parity, ResolvedRtuConfig, RtuConfig, RtuSerialFormat, RtuTimingMode, StopBits,
};
use rusty_modbus_rtu::{RtuConfigError, RtuUnitIdRole};

const TIMEOUT: Duration = Duration::from_secs(1);

fn resolve(baud_rate: u32, format: RtuSerialFormat) -> ResolvedRtuConfig {
    RtuConfig::new(baud_rate, format, TIMEOUT)
        .unwrap()
        .resolve()
}

// ── Character format (serial guide V1.02, §2.5.1) ──────────────────

#[test]
fn each_format_has_its_parity_and_stop_bits() {
    for (format, parity, stop_bits) in [
        (RtuSerialFormat::EightEvenOne, Parity::Even, StopBits::One),
        (RtuSerialFormat::EightOddOne, Parity::Odd, StopBits::One),
        (RtuSerialFormat::EightNoneTwo, Parity::None, StopBits::Two),
        (RtuSerialFormat::EightNoneOne, Parity::None, StopBits::One),
    ] {
        let resolved = resolve(19_200, format);
        assert_eq!(resolved.parity(), parity);
        assert_eq!(resolved.stop_bits(), stop_bits);
    }
}

#[test]
fn a_baud_rate_of_zero_is_refused() {
    assert_eq!(
        RtuConfig::new(0, RtuSerialFormat::EightEvenOne, TIMEOUT),
        Err(RtuConfigError::ZeroBaudRate)
    );
}

// ── Unit identifiers (serial guide V1.02, §2.2) ────────────────────

#[test]
fn unit_id_roles_enforce_serial_address_classes() {
    for unit_id in [0, 1, 247] {
        assert_eq!(RtuUnitIdRole::ClientDestination.validate(unit_id), Ok(()));
    }
    for unit_id in [248, 255] {
        assert!(RtuUnitIdRole::ClientDestination.validate(unit_id).is_err());
    }

    for unit_id in [1, 247] {
        assert_eq!(RtuUnitIdRole::ResponderSource.validate(unit_id), Ok(()));
    }
    for unit_id in [0, 248, 255] {
        assert!(RtuUnitIdRole::ResponderSource.validate(unit_id).is_err());
    }
}

// ── t1.5 and t3.5 (serial guide V1.02, §2.5.1.1) ───────────────────

#[test]
fn timers_through_19200_baud_follow_the_character_time() {
    // 1.5 and 3.5 characters of 11 bits, and of 10 for 8N1, rounded up.
    for (baud_rate, format, t1_5, t3_5) in [
        (9_600, RtuSerialFormat::EightEvenOne, 1_718_750, 4_010_417),
        (9_600, RtuSerialFormat::EightNoneOne, 1_562_500, 3_645_834),
        (19_200, RtuSerialFormat::EightOddOne, 859_375, 2_005_209),
    ] {
        let resolved = resolve(baud_rate, format);
        assert_eq!(resolved.t1_5(), Duration::from_nanos(t1_5));
        assert_eq!(resolved.t3_5(), Duration::from_nanos(t3_5));
        assert_eq!(resolved.timing_mode(), RtuTimingMode::CharacterCalculated);
    }
}

#[test]
fn timers_above_19200_baud_are_fixed() {
    for baud_rate in [19_201, 38_400, 57_600, 115_200, 230_400] {
        let resolved = resolve(baud_rate, RtuSerialFormat::EightEvenOne);
        assert_eq!(resolved.t1_5(), Duration::from_micros(750));
        assert_eq!(resolved.t3_5(), Duration::from_micros(1_750));
        assert_eq!(
            resolved.timing_mode(),
            RtuTimingMode::FixedHighSpeedRecommendation
        );
    }
}

// ── RTU-over-TCP Integration ──────────────────────────────────────

#[tokio::test]
async fn rtu_over_tcp_round_trip() {
    use bytes::Bytes;
    use futures_util::{SinkExt, StreamExt};
    use rusty_modbus_frame::frame::{Frame, FrameHeader};
    use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
    use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
    use tokio::net::TcpListener;
    use tokio_util::codec::Framed;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Server echoes one frame
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut framed = Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
        if let Some(Ok(frame)) = framed.next().await {
            let _ = framed.send(frame).await;
        }
    });

    let config = rusty_modbus_tcp::config::TcpConfig::default();
    let (mut sink, mut stream) =
        rusty_modbus_rtu::rtu_tcp::RtuOverTcpTransport::connect(addr, config)
            .await
            .unwrap();

    // Send FC06 request as RTU frame: its response is an echo
    let frame = Frame {
        header: FrameHeader::Rtu { unit_id: 0x01 },
        pdu: Bytes::from_static(&[0x06, 0x00, 0x6B, 0x00, 0x03]),
    };
    sink.send(frame).await.unwrap();

    let resp = stream.recv().await.unwrap();
    assert_eq!(resp.unit_id(), 0x01);
    assert_eq!(&resp.pdu[..], &[0x06, 0x00, 0x6B, 0x00, 0x03]);

    server.await.unwrap();
}
