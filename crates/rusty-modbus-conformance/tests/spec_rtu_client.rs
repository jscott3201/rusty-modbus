//! Spec: RTU over the pipelined `ModbusClient`.
//!
//! RTU frames carry no transaction ID, so the client must be single-in-flight
//! and match each response to the one outstanding request. Before the fix the
//! reader dispatched every RTU response to `TransactionId(0)`, which never
//! matched a registered transaction, so every request timed out.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
use rusty_modbus_core::crc::crc16;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_rtu::RtuOverTcpTransport;
use rusty_modbus_tcp::config::TcpConfig;
use rusty_modbus_types::UnitId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::codec::Framed;

/// An RTU-over-TCP device that answers FC 0x03 with fixed registers, echoing the
/// request's unit ID back on the RTU response frame.
async fn start_rtu_tcp_device(registers: Vec<u16>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let regs = registers.clone();
            tokio::spawn(async move {
                let mut framed =
                    Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
                while let Some(Ok(frame)) = framed.next().await {
                    let unit_id = frame.unit_id();
                    let fc = frame.pdu[0];
                    let resp_pdu = if fc == 0x03 {
                        let mut pdu = vec![0x03, (regs.len() * 2) as u8];
                        for &r in &regs {
                            pdu.extend_from_slice(&r.to_be_bytes());
                        }
                        pdu
                    } else {
                        vec![fc | 0x80, 0x01]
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

    tokio::time::sleep(Duration::from_millis(10)).await;
    addr
}

async fn start_rtu_tcp_device_with_foreign_response() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut framed = Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
        let request = framed.next().await.unwrap().unwrap();
        let unit_id = request.unit_id();

        framed
            .send(Frame {
                header: FrameHeader::Rtu {
                    unit_id: unit_id + 1,
                },
                pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x11]),
            })
            .await
            .unwrap();
        framed
            .send(Frame {
                header: FrameHeader::Rtu { unit_id },
                pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
            })
            .await
            .unwrap();
    });

    addr
}

#[tokio::test]
async fn rtu_client_matches_sequential_requests() {
    let addr = start_rtu_tcp_device(vec![0x1234, 0x5678]).await;
    let (sink, stream) = RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap();
    let config = ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_rtu_transport(sink, stream, config);

    // Each sequential request must be matched to its response. Before the fix
    // these all timed out (responses went to TransactionId(0)).
    for _ in 0..5 {
        let regs = client
            .read_holding_registers(UnitId(1), 0, 2)
            .await
            .unwrap();
        assert_eq!(regs, vec![0x1234, 0x5678]);
    }

    client.shutdown().await;
}

#[tokio::test]
async fn rtu_client_forces_single_in_flight() {
    // Even when the caller requests a high concurrency, an RTU client must clamp
    // to one in-flight request (half-duplex). We can't observe max_in_flight
    // directly, but a burst of concurrent calls must all still succeed (they are
    // serialized by the single permit and matched FIFO).
    let addr = start_rtu_tcp_device(vec![0x00AA]).await;
    let (sink, stream) = RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap();
    let config = ClientConfig {
        timeout: Duration::from_secs(2),
        max_in_flight: 16,
        ..ClientConfig::default()
    };
    let client = std::sync::Arc::new(ModbusClient::from_rtu_transport(sink, stream, config));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let c = std::sync::Arc::clone(&client);
        handles.push(tokio::spawn(async move {
            c.read_holding_registers(UnitId(1), 0, 1).await
        }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap().unwrap(), vec![0x00AA]);
    }
}

#[tokio::test]
async fn rtu_client_ignores_other_unit_before_matching_response() {
    let addr = start_rtu_tcp_device_with_foreign_response().await;
    let (sink, stream) = RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap();
    let config = ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_rtu_transport(sink, stream, config);

    let registers = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap();
    assert_eq!(registers, vec![0x002A]);
}

fn adu(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut adu = [&[unit_id], pdu].concat();
    let crc = crc16(&adu);
    adu.extend_from_slice(&crc.to_le_bytes());
    adu
}

#[tokio::test]
async fn a_bad_frame_closes_rtu_over_tcp() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let device = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 8];
        stream.read_exact(&mut request).await.unwrap();
        let mut bad = adu(1, &[0x03, 2, 0, 1]);
        bad[6] ^= 1;
        stream.write_all(&bad).await.unwrap();
        // The end comes while the client still exists, so a bridge that takes one
        // connection is free again.
        stream.read(&mut request).await.unwrap()
    });

    let (sink, stream) = RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap();
    let mut config = ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    };
    config.retry.max_retries = 0;
    let client = ModbusClient::from_rtu_transport(sink, stream, config);

    let error = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap_err();
    assert!(!client.is_connected(), "after {error}");
    let error = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::NotConnected), "{error:?}");
    let received = tokio::time::timeout(Duration::from_secs(5), device).await;
    assert_eq!(received.expect("the connection is open").unwrap(), 0);
    drop(client);
}
