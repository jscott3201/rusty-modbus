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
fn a_request_can_go_to_units_0_to_247() {
    for unit_id in [0, 1, 247] {
        assert_eq!(RtuUnitIdRole::ClientDestination.validate(unit_id), Ok(()));
    }
    for unit_id in [248, 255] {
        assert!(RtuUnitIdRole::ClientDestination.validate(unit_id).is_err());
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

#[test]
fn the_quiet_time_is_never_shorter_than_t3_5() {
    let config =
        |baud_rate| RtuConfig::new(baud_rate, RtuSerialFormat::EightEvenOne, TIMEOUT).unwrap();
    let default = config(19_200);
    assert_eq!(default.quiet_time(), Duration::from_millis(200));
    assert_eq!(default.turnaround_time(), Duration::from_millis(100));

    let t3_5 = default.resolve().t3_5();
    let shortest = default.with_quiet_time(t3_5).unwrap();
    assert_eq!(shortest.quiet_time(), t3_5);
    assert_eq!(shortest.resolve().quiet_time(), t3_5);
    let quiet_time = t3_5 - Duration::from_nanos(1);
    assert_eq!(
        default.with_quiet_time(quiet_time),
        Err(RtuConfigError::QuietTimeTooShort { quiet_time, t3_5 })
    );

    // At 110 baud, t3.5 alone is longer than the usual default.
    let slow = config(110);
    assert!(slow.resolve().t3_5() > default.quiet_time());
    assert_eq!(slow.quiet_time(), slow.resolve().t3_5());

    let turnaround = default.with_turnaround_time(Duration::ZERO).resolve();
    assert_eq!(turnaround.turnaround_time(), Duration::ZERO);
    assert_eq!(turnaround.quiet_time(), default.quiet_time());
}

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

/// The connection closes after a timeout, so no retry can go out. That must not look like a
/// fault of the network.
#[tokio::test]
async fn a_read_from_a_dead_device_over_tcp_is_a_timeout_with_retries_too() {
    use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
    use rusty_modbus_rtu::RtuOverTcpTransport;
    use rusty_modbus_tcp::TcpConfig;
    use rusty_modbus_types::UnitId;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    let short = Duration::from_millis(50);
    // The timeout of the transport ends first, or that of the client.
    for (read_timeout, client_timeout) in [(short, TIMEOUT), (TIMEOUT, short)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            received.len()
        });

        let config = TcpConfig {
            read_timeout: Some(read_timeout),
            ..TcpConfig::default()
        };
        let (sink, stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();
        let config = ClientConfig {
            timeout: client_timeout,
            ..ClientConfig::default()
        };
        assert!(config.retry.max_retries > 0);
        let client = ModbusClient::from_rtu_transport(sink, stream, config);

        let error = client
            .read_holding_registers(UnitId(1), 0, 1)
            .await
            .unwrap_err();
        let ClientError::RetriesExhausted { last_error, .. } = error else {
            panic!("{error:?} with a timeout of {read_timeout:?} for the answer");
        };
        assert!(matches!(*last_error, ClientError::Timeout));
        assert_eq!(device.await.unwrap(), 8, "one request was sent");
    }
}

/// RTU-over-TCP has no request number, so a request whose answer did not come in time
/// is the last one on its connection.
#[tokio::test]
async fn a_late_answer_over_tcp_is_not_the_answer_to_the_next_request() {
    use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
    use rusty_modbus_core::crc::crc16;
    use rusty_modbus_rtu::RtuOverTcpTransport;
    use rusty_modbus_tcp::{TcpConfig, TransportError};
    use rusty_modbus_types::UnitId;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    let short = Duration::from_millis(50);
    // The timeout of the transport ends first, or that of the caller.
    for (read_timeout, client_timeout) in [(short, TIMEOUT), (TIMEOUT, short)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let device = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 8];
            stream.read_exact(&mut request).await.unwrap();
            let sees_another = stream.read_exact(&mut request).await.is_ok();
            if sees_another {
                let mut late = vec![1, 0x03, 2, 0, 99];
                let crc = crc16(&late);
                late.extend_from_slice(&crc.to_le_bytes());
                stream.write_all(&late).await.unwrap();
            }
            sees_another
        });

        let config = TcpConfig {
            read_timeout: Some(read_timeout),
            ..TcpConfig::default()
        };
        let (sink, stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();
        let mut config = ClientConfig {
            timeout: client_timeout,
            ..ClientConfig::default()
        };
        config.retry.max_retries = 0;
        let client = ModbusClient::from_rtu_transport(sink, stream, config);

        let first = client.read_holding_registers(UnitId(1), 0, 1).await;
        let Err(ClientError::RetriesExhausted { last_error, .. }) = first else {
            panic!("{first:?}");
        };
        assert!(matches!(*last_error, ClientError::Timeout));

        let next = client.read_holding_registers(UnitId(1), 7, 1).await;
        assert!(
            matches!(
                next,
                Err(ClientError::NotConnected
                    | ClientError::Transport(TransportError::Disconnected))
            ),
            "{next:?} with a timeout of {read_timeout:?} for the answer"
        );
        // The device sees the end while the client still exists.
        let sees_another = timeout(TIMEOUT, device).await;
        assert!(!sees_another.expect("the connection is open").unwrap());
        assert!(!client.is_connected());
    }
}
