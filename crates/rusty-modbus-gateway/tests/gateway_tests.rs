//! Integration tests for the Modbus gateway.
//!
//! Uses RTU-over-TCP backends to simulate serial devices (CI-friendly).

use std::net::SocketAddr;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_frame::rtu::append_frame;
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_gateway::{GatewayConfig, ModbusGateway, RouteEntry};
use rusty_modbus_tcp::{TcpConfig, TcpTransport, TransportConnect, TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MbapHeader, UnitId};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::codec::Framed;

/// Start an RTU-over-TCP echo device that responds to FC 0x03 with fixed registers.
async fn start_rtu_device(registers: Vec<u16>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let regs = registers.clone();
            tokio::spawn(async move {
                let mut framed =
                    Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
                while let Some(Ok(frame)) = framed.next().await {
                    let fc = frame.pdu[0];
                    let unit_id = frame.unit_id();

                    let resp_pdu = if fc == 0x03 {
                        let byte_count = (regs.len() * 2) as u8;
                        let mut pdu = vec![0x03, byte_count];
                        for &r in &regs {
                            pdu.extend_from_slice(&r.to_be_bytes());
                        }
                        pdu
                    } else if fc == 0x06 {
                        // Echo write single register.
                        frame.pdu.to_vec()
                    } else {
                        vec![fc | 0x80, 0x01] // IllegalFunction
                    };

                    let resp = Frame {
                        header: FrameHeader::Rtu { unit_id },
                        pdu: Bytes::from(resp_pdu),
                    };
                    if framed.send(resp).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    // Give listener time to start.
    tokio::time::sleep(Duration::from_millis(10)).await;
    addr
}

fn client_config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(3),
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn gateway_routes_request_to_backend() {
    let device_addr = start_rtu_device(vec![0xAAAA, 0xBBBB]).await;

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device_addr)],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let gw_addr = gateway.local_addr();

    let client = ModbusClient::connect(gw_addr, client_config())
        .await
        .unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 0, 2)
        .await
        .unwrap();
    assert_eq!(regs, vec![0xAAAA, 0xBBBB]);
}

#[tokio::test]
async fn gateway_relays_a_response_whole_when_its_start_looks_like_a_frame() {
    // The first register is the CRC of the three bytes before it on the RTU side.
    let registers = vec![0x2133, 0x1234];
    let device_addr = start_rtu_device(registers.clone()).await;
    let gateway = ModbusGateway::start(GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device_addr)],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    })
    .await
    .unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), client_config())
        .await
        .unwrap();

    let received = client
        .read_holding_registers(UnitId(1), 0, 2)
        .await
        .unwrap();

    assert_eq!(received, registers);
}

#[tokio::test]
async fn gateway_returns_path_unavailable_for_unrouted_unit_id() {
    let device_addr = start_rtu_device(vec![0x1234]).await;

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=5, device_addr)],
        serial_timeout: Duration::from_secs(1),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), client_config())
        .await
        .unwrap();

    // Unit ID 20 is not in any route.
    let result = client.read_holding_registers(UnitId(20), 0, 1).await;
    match result {
        Err(ClientError::Exception(exc)) => {
            assert_eq!(exc.exception_code, ExceptionCode::GatewayPathUnavailable);
        }
        other => panic!("expected GatewayPathUnavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn gateway_returns_timeout_for_unresponsive_device() {
    // Bind a listener but never respond.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        // Accept but never send any response.
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut framed =
                    Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
                // Read one frame then drop (simulate unresponsive device).
                let _ = framed.next().await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            });
        }
    });

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, dead_addr)],
        serial_timeout: Duration::from_millis(500),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let client = ModbusClient::connect(
        gateway.local_addr(),
        ClientConfig {
            timeout: Duration::from_secs(5),
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();

    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    match result {
        Err(ClientError::Exception(exc)) => {
            assert_eq!(
                exc.exception_code,
                ExceptionCode::GatewayTargetDeviceFailedToRespond
            );
        }
        other => panic!("expected GatewayTargetDeviceFailedToRespond, got {other:?}"),
    }
}

#[tokio::test]
async fn gateway_multiple_routes() {
    let dev1 = start_rtu_device(vec![0x0001]).await;
    let dev2 = start_rtu_device(vec![0x0002]).await;

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![
            RouteEntry::new(1..=10, dev1),
            RouteEntry::new(11..=20, dev2),
        ],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), client_config())
        .await
        .unwrap();

    let r1 = client
        .read_holding_registers(UnitId(5), 0, 1)
        .await
        .unwrap();
    let r2 = client
        .read_holding_registers(UnitId(15), 0, 1)
        .await
        .unwrap();

    assert_eq!(r1, vec![0x0001]);
    assert_eq!(r2, vec![0x0002]);
}

/// Start an RTU device that answers every request with a 1-register body but
/// stamps the response with a chosen unit_id / function code — used to simulate
/// shared-bus cross-talk (wrong slave) or a desynchronized response (wrong FC).
async fn start_misbehaving_rtu_device(resp_unit: u8, resp_fc: u8) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut framed =
                    Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
                while let Some(Ok(_frame)) = framed.next().await {
                    let resp = Frame {
                        header: FrameHeader::Rtu { unit_id: resp_unit },
                        pdu: Bytes::from(vec![resp_fc, 0x02, 0x12, 0x34]),
                    };
                    if framed.send(resp).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    tokio::time::sleep(Duration::from_millis(10)).await;
    addr
}

#[tokio::test]
async fn gateway_rejects_response_from_wrong_unit_id() {
    // Client addresses unit 1, but the device stamps its reply with unit 7
    // (cross-talk on a shared bus). The gateway must NOT relay it as unit 1.
    let device_addr = start_misbehaving_rtu_device(7, 0x03).await;

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device_addr)],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), client_config())
        .await
        .unwrap();

    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    match result {
        Err(ClientError::Exception(exc)) => assert_eq!(
            exc.exception_code,
            ExceptionCode::GatewayTargetDeviceFailedToRespond
        ),
        other => panic!("expected GatewayTargetDeviceFailedToRespond, got {other:?}"),
    }
}

#[tokio::test]
async fn gateway_rejects_response_with_wrong_function_code() {
    // Correct unit, but the device answers an FC03 request with an FC04 body.
    let device_addr = start_misbehaving_rtu_device(1, 0x04).await;

    let gw_config = GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device_addr)],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    };

    let gateway = ModbusGateway::start(gw_config).await.unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), client_config())
        .await
        .unwrap();

    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    match result {
        Err(ClientError::Exception(exc)) => assert_eq!(
            exc.exception_code,
            ExceptionCode::GatewayTargetDeviceFailedToRespond
        ),
        other => panic!("expected GatewayTargetDeviceFailedToRespond, got {other:?}"),
    }
}

/// Sends each request PDU to unit 1 through a gateway, and returns the response PDUs and
/// what the device received.
async fn exchange_raw(
    requests: &[&'static [u8]],
    answers: &[&'static [u8]],
) -> (Vec<Bytes>, Vec<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let device_addr = listener.local_addr().unwrap();
    let answers = answers.to_vec();
    let device = tokio::spawn(async move {
        let mut received = Vec::new();
        for answer in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 256];
            let size = stream.read(&mut request).await.unwrap();
            request.truncate(size);
            received.push(request);
            if size == 0 {
                continue;
            }
            let mut bytes = BytesMut::new();
            let answer = Frame {
                header: FrameHeader::Rtu { unit_id: 1 },
                pdu: Bytes::from_static(answer),
            };
            append_frame(&answer, &mut bytes).unwrap();
            stream.write_all(&bytes).await.unwrap();
        }
        received
    });

    let gateway = ModbusGateway::start(GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device_addr)],
        serial_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    })
    .await
    .unwrap();
    let (mut sink, mut stream) = TcpTransport::connect(TcpConfig::default(), gateway.local_addr())
        .await
        .unwrap();

    let mut responses = Vec::new();
    for (number, request) in (1..).zip(requests) {
        let request = Frame {
            header: FrameHeader::Mbap(MbapHeader::new(number, 1, request.len() as u16)),
            pdu: Bytes::from_static(request),
        };
        sink.send(request).await.unwrap();
        responses.push(stream.recv().await.unwrap().pdu);
    }
    (responses, device.await.unwrap())
}

#[tokio::test]
async fn gateway_forwards_return_query_data_but_no_custom_function() {
    const ECHO: &[u8] = &[0x08, 0, 0, 0xA5, 0x37];
    let (responses, received) = exchange_raw(&[ECHO, &[0x41, 1, 2]], &[ECHO, ECHO]).await;

    let path_unavailable = ExceptionCode::GatewayPathUnavailable.code();
    assert_eq!(responses[0], ECHO);
    assert_eq!(responses[1][..], [0xC1, path_unavailable]);
    assert_eq!(received[0][1..=ECHO.len()], *ECHO);
    assert!(received[1].is_empty(), "the custom request was sent");
}

/// The device has done what it repeats. After an exception, the caller could send it again.
#[tokio::test]
async fn gateway_forwards_a_repeated_value_that_does_not_decode() {
    let requests: &[&'static [u8]] = &[&[0x05, 0, 0, 0x55, 0], &[0x08, 0, 0, 0xA5]];
    let (responses, _) = exchange_raw(requests, requests).await;
    assert_eq!(responses, requests);
}

/// The client that asked decides whether to ask again.
#[tokio::test]
async fn gateway_passes_on_that_a_device_is_busy() {
    const BUSY: &[u8] = &[0x83, 6];
    let (responses, received) = exchange_raw(&[&[0x03, 0, 0, 0, 1]], &[BUSY]).await;
    assert_eq!(responses, [BUSY]);
    assert_eq!(received.len(), 1);
}

/// Only the client that asked can say what the bits are worth.
#[tokio::test]
async fn gateway_forwards_bits_that_were_not_asked_for() {
    const ANSWER: &[u8] = &[0x01, 1, 0xFF];
    let (responses, _) = exchange_raw(&[&[0x01, 0, 0, 0, 3]], &[ANSWER]).await;
    assert_eq!(responses, [ANSWER]);
}

#[tokio::test]
async fn gateway_sends_what_goes_to_unit_0_to_every_backend() {
    const REQUESTS: [&[u8]; 2] = [&[0x06, 0, 1, 0, 7], &[0x03, 0, 0, 0, 1]];
    let mut listeners = Vec::new();
    let mut routes = Vec::new();
    for unit_id in [1, 2] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        routes.push(RouteEntry::new(unit_id..=unit_id, address));
        listeners.push(listener);
    }
    let gateway = ModbusGateway::start(GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes,
        ..GatewayConfig::default()
    })
    .await
    .unwrap();
    let (mut sink, _stream) = TcpTransport::connect(TcpConfig::default(), gateway.local_addr())
        .await
        .unwrap();

    for (number, request) in (1..).zip(REQUESTS) {
        let frame = Frame {
            header: FrameHeader::Mbap(MbapHeader::new(number, 0, request.len() as u16)),
            pdu: Bytes::from_static(request),
        };
        sink.send(frame).await.unwrap();
        for listener in &listeners {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            assert_eq!(received[0], 0);
            assert_eq!(received[1..received.len() - 2], *request);
        }
    }
}
