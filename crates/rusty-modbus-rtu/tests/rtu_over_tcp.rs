//! Integration tests for RTU-over-TCP transport.
//!
//! CI-friendly — no serial hardware required.

use bytes::{Bytes, BytesMut};
use rusty_modbus_codec::{ResponsePdu, decode_response};
use rusty_modbus_core::rtu::check_frame;
use rusty_modbus_frame::FrameError;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_frame::rtu::append_frame;
use rusty_modbus_rtu::LengthRule;
use rusty_modbus_rtu::rtu_tcp::RtuOverTcpTransport;
use rusty_modbus_tcp::TransportError;
use rusty_modbus_tcp::config::TcpConfig;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Start an RTU-over-TCP echo server on an ephemeral port.
async fn start_rtu_tcp_echo_server() -> SocketAddr {
    use futures_util::{SinkExt, StreamExt};
    use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
    use tokio_util::codec::Framed;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut framed = Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
        // Echo back up to 10 frames.
        for _ in 0..10 {
            match framed.next().await {
                Some(Ok(frame)) => {
                    if framed.send(frame).await.is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
    });

    addr
}

/// Start an RTU-over-TCP server that answers one request with this response PDU.
async fn start_rtu_tcp_modbus_server(response_pdu: &'static [u8]) -> SocketAddr {
    use futures_util::{SinkExt, StreamExt};
    use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
    use tokio_util::codec::Framed;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut framed = Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));

        if let Some(Ok(req_frame)) = framed.next().await {
            let resp_frame = Frame {
                header: FrameHeader::Rtu {
                    unit_id: req_frame.unit_id(),
                },
                pdu: Bytes::from_static(response_pdu),
            };
            let _ = framed.send(resp_frame).await;
        }
    });

    addr
}

fn make_rtu_frame(unit_id: u8, pdu: &[u8]) -> Frame {
    Frame {
        header: FrameHeader::Rtu { unit_id },
        pdu: Bytes::copy_from_slice(pdu),
    }
}

#[tokio::test]
async fn rtu_over_tcp_echo_roundtrip() {
    let addr = start_rtu_tcp_echo_server().await;
    let config = TcpConfig {
        connect_timeout: Duration::from_secs(2),
        ..TcpConfig::default()
    };

    let (mut sink, mut stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();

    // Send a WriteSingleRegister request, whose response is an echo.
    let pdu = [0x06, 0x00, 0x00, 0x00, 0x01];
    let frame = make_rtu_frame(0x01, &pdu);
    sink.send(frame).await.unwrap();

    // Receive the echo.
    let response = stream.recv().await.unwrap();
    assert_eq!(response.unit_id(), 0x01);
    assert_eq!(&response.pdu[..], &pdu);
}

#[tokio::test]
async fn rtu_over_tcp_full_modbus_decode() {
    // FC 0x03, byte_count=4, regs=[0xABCD, 0x1234]
    let addr = start_rtu_tcp_modbus_server(&[0x03, 0x04, 0xAB, 0xCD, 0x12, 0x34]).await;
    let config = TcpConfig {
        connect_timeout: Duration::from_secs(2),
        ..TcpConfig::default()
    };

    let (mut sink, mut stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();

    // Send request: FC 0x03, start=0x0000, qty=0x0002
    let request_pdu = [0x03, 0x00, 0x00, 0x00, 0x02];
    sink.send(make_rtu_frame(0x01, &request_pdu)).await.unwrap();

    // Receive and decode response.
    let response = stream.recv().await.unwrap();
    let decoded = decode_response(&response.pdu).unwrap();
    match decoded {
        ResponsePdu::ReadHoldingRegisters(rhr) => {
            assert_eq!(rhr.count(), 2);
            assert_eq!(rhr.register(0), 0xABCD);
            assert_eq!(rhr.register(1), 0x1234);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn rtu_over_tcp_response_ends_where_its_byte_count_says() {
    // The first register is the CRC of the three bytes before it, so the first five
    // bytes of the response look like a frame.
    const RESPONSE: &[u8] = &[0x03, 0x04, 0x21, 0x33, 0x12, 0x34];
    assert!(check_frame(&[0x01, 0x03, 0x04, 0x21, 0x33]).is_ok());

    let addr = start_rtu_tcp_modbus_server(RESPONSE).await;
    let config = TcpConfig {
        connect_timeout: Duration::from_secs(2),
        ..TcpConfig::default()
    };
    let (mut sink, mut stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();

    sink.send(make_rtu_frame(0x01, &[0x03, 0, 0, 0, 2]))
        .await
        .unwrap();
    let response = stream.recv().await.unwrap();
    assert_eq!(&response.pdu[..], RESPONSE);
}

#[tokio::test]
async fn rtu_over_tcp_disconnect_detection() {
    let addr = start_rtu_tcp_echo_server().await;
    let config = TcpConfig {
        connect_timeout: Duration::from_secs(2),
        read_timeout: Some(Duration::from_secs(1)),
        ..TcpConfig::default()
    };

    let (_sink, mut stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();

    // Don't send anything — server will close after accept.
    // Give server time to close.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // recv should return Timeout or Disconnected.
    let result = stream.recv().await;
    assert!(result.is_err(), "expected error, got {result:?}");
}

#[tokio::test]
async fn rtu_over_tcp_answers_a_reader_that_already_waits() {
    let addr = start_rtu_tcp_echo_server().await;
    let config = TcpConfig {
        connect_timeout: Duration::from_secs(2),
        ..TcpConfig::default()
    };

    let (mut sink, mut stream) = RtuOverTcpTransport::connect(addr, config).await.unwrap();

    // WriteSingleRegister responses are echoes.
    for unit_id in 1..=3u8 {
        let pdu = [0x06, 0x00, unit_id, 0x00, 0x01];
        let reader = tokio::spawn(async move {
            let response = stream.recv().await;
            (stream, response)
        });
        tokio::task::yield_now().await;
        sink.send(make_rtu_frame(unit_id, &pdu)).await.unwrap();

        let (returned, response) = reader.await.unwrap();
        stream = returned;
        let response = response.unwrap();
        assert_eq!((response.unit_id(), &response.pdu[..]), (unit_id, &pdu[..]));
    }
}

#[tokio::test]
async fn rtu_over_tcp_diagnostics_and_custom_functions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (mut sink, mut stream) = RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap();
    let (mut server, _) = listener.accept().await.unwrap();

    // A custom function is not sent without the length of its answer.
    let error = sink.send(make_rtu_frame(1, &[0x41, 9])).await.unwrap_err();
    assert!(matches!(
        error,
        TransportError::Frame(FrameError::IndeterminateRtuFrameLength {
            function_code: 0x41
        })
    ));

    // The answer to Return Query Data is as long as the request.
    let custom_length = LengthRule::CountU8 { at: 0 };
    for (request, answer) in [
        (&[0x08, 0, 0, 0xA5, 0x37][..], &[0x08, 0, 0, 0xA5, 0x37][..]),
        (&[0x41, 9], &[0x41, 2, 7, 8]),
    ] {
        let frame = make_rtu_frame(1, request);
        if request[0] == 0x41 {
            sink.send_with_answer_length(frame, custom_length).await
        } else {
            sink.send(frame).await
        }
        .unwrap();

        let mut received = vec![0; request.len() + 3];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(received[1..=request.len()], *request);

        let mut bytes = BytesMut::new();
        append_frame(&make_rtu_frame(1, answer), &mut bytes).unwrap();
        server.write_all(&bytes).await.unwrap();
        assert_eq!(stream.recv().await.unwrap().pdu[..], *answer);
    }
}
