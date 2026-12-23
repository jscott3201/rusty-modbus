//! Gateway conformance tests.
//!
//! Verifies MBAP ↔ RTU translation per TCP Guide §3.1.2,
//! gateway exception codes per V1.1b3 §7, and that a response from the RTU side
//! may arrive in pieces.

use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_core::crc::crc16;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_gateway::routing::RouteTable;
use rusty_modbus_gateway::translator::{make_exception_frame, mbap_to_rtu, rtu_to_mbap};
use rusty_modbus_gateway::{GatewayConfig, ModbusGateway, RouteEntry};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE, MbapHeader, TransactionId, UnitId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ── §3.1.2 Frame Translation ──────────────────────────────────────

#[test]
fn spec_3_1_2_mbap_to_rtu_preserves_pdu() {
    // Gateway strips MBAP header, creates RTU frame with unit ID
    let pdu = Bytes::from_static(&[0x03, 0x00, 0x6B, 0x00, 0x03]);
    let mbap_frame = Frame {
        header: FrameHeader::Mbap(MbapHeader::new(42, 0x01, pdu.len() as u16)),
        pdu: pdu.clone(),
    };

    let rtu = mbap_to_rtu(&mbap_frame);
    assert_eq!(rtu.unit_id(), 0x01);
    assert_eq!(
        &rtu.pdu[..],
        &pdu[..],
        "PDU must be preserved during translation"
    );
}

#[test]
fn spec_3_1_2_rtu_to_mbap_restores_transaction_id() {
    // Gateway must use the ORIGINAL transaction ID from the TCP request
    let rtu_pdu = Bytes::from_static(&[0x03, 0x06, 0x02, 0x2B, 0x00, 0x00, 0x00, 0x64]);
    let rtu_frame = Frame {
        header: FrameHeader::Rtu { unit_id: 0x01 },
        pdu: rtu_pdu.clone(),
    };

    let mbap = rtu_to_mbap(&rtu_frame, TransactionId(0x1234), 0x01);
    match mbap.header {
        FrameHeader::Mbap(h) => {
            assert_eq!(
                h.transaction_id.get(),
                0x1234,
                "must use original transaction ID"
            );
            assert_eq!(h.unit_id, 0x01);
            assert_eq!(h.protocol_id.get(), 0x0000);
        }
        _ => panic!("expected MBAP header"),
    }
    assert_eq!(&mbap.pdu[..], &rtu_pdu[..]);
}

#[test]
fn spec_3_1_2_round_trip_preserves_data() {
    // MBAP → RTU → MBAP should preserve all PDU data
    let pdu = Bytes::from_static(&[0x06, 0x00, 0x01, 0x00, 0x03]);
    let original = Frame {
        header: FrameHeader::Mbap(MbapHeader::new(99, 0x05, pdu.len() as u16)),
        pdu: pdu.clone(),
    };

    let rtu = mbap_to_rtu(&original);
    let restored = rtu_to_mbap(&rtu, TransactionId(99), 0x05);

    assert_eq!(&restored.pdu[..], &pdu[..]);
    match restored.header {
        FrameHeader::Mbap(h) => {
            assert_eq!(h.transaction_id.get(), 99);
            assert_eq!(h.unit_id, 0x05);
        }
        _ => panic!("expected MBAP"),
    }
}

#[test]
fn spec_3_1_2_rtu_to_mbap_rejects_oversized_public_pdu() {
    let rtu = Frame {
        header: FrameHeader::Rtu { unit_id: 0x05 },
        pdu: Bytes::from(vec![0x03; MAX_PDU_SIZE + 1]),
    };

    let mbap = rtu_to_mbap(&rtu, TransactionId(99), 0x05);

    match mbap.header {
        FrameHeader::Mbap(h) => {
            assert_eq!(h.transaction_id.get(), 99);
            assert_eq!(h.unit_id, 0x05);
            assert_eq!(h.pdu_length(), 2);
        }
        _ => panic!("expected MBAP"),
    }
    assert_eq!(
        &mbap.pdu[..],
        &[
            0x83,
            ExceptionCode::GatewayTargetDeviceFailedToRespond.code()
        ]
    );
}

// ── §7 Gateway Exception Codes ────────────────────────────────────

#[test]
fn spec_7_gateway_path_unavailable() {
    // Exception 0x0A: "indicates that the gateway was unable to allocate
    //                   an internal communication path"
    let frame = make_exception_frame(
        TransactionId(1),
        0x01,
        0x03,
        ExceptionCode::GatewayPathUnavailable.code(),
    );
    assert_eq!(&frame.pdu[..], &[0x83, 0x0A]);
}

#[test]
fn spec_7_gateway_target_failed() {
    // Exception 0x0B: "indicates that no response was obtained from the target device"
    let frame = make_exception_frame(
        TransactionId(1),
        0x01,
        0x03,
        ExceptionCode::GatewayTargetDeviceFailedToRespond.code(),
    );
    assert_eq!(&frame.pdu[..], &[0x83, 0x0B]);
}

// ── Serial guide §2.5.1.1, a response in pieces ───────────────────

#[tokio::test]
async fn a_response_in_pieces_goes_through_the_gateway_whole() {
    let mut response = vec![1, 0x03, 4, 0x12, 0x34, 0x56, 0x78];
    let crc = crc16(&response);
    response.extend_from_slice(&crc.to_le_bytes());
    let splits = 1..response.len();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let device = listener.local_addr().unwrap();
    let requests = splits.clone();
    tokio::spawn(async move {
        // The gateway connects once for each request.
        for split in requests {
            let (mut line, _) = listener.accept().await.unwrap();
            line.set_nodelay(true).unwrap();
            let mut request = [0; 8];
            line.read_exact(&mut request).await.unwrap();
            line.write_all(&response[..split]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            line.write_all(&response[split..]).await.unwrap();
        }
    });

    let gateway = ModbusGateway::start(GatewayConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        routes: vec![RouteEntry::new(1..=10, device)],
        ..GatewayConfig::default()
    })
    .await
    .unwrap();
    let client = ModbusClient::connect(gateway.local_addr(), ClientConfig::default())
        .await
        .unwrap();
    for split in splits {
        let registers = client.read_holding_registers(UnitId(1), 0, 2).await;
        assert_eq!(registers.unwrap(), [0x1234, 0x5678], "split at {split}");
    }
}

// ── Routing Table ─────────────────────────────────────────────────

#[test]
fn routing_resolve_within_range() {
    use rusty_modbus_gateway::config::RouteEntry;
    let table = RouteTable::new(vec![
        RouteEntry::new(1..=10, "127.0.0.1:5001".parse().unwrap()),
        RouteEntry::new(11..=20, "127.0.0.1:5002".parse().unwrap()),
    ]);

    assert_eq!(table.resolve(1), Some("127.0.0.1:5001".parse().unwrap()));
    assert_eq!(table.resolve(10), Some("127.0.0.1:5001".parse().unwrap()));
    assert_eq!(table.resolve(11), Some("127.0.0.1:5002".parse().unwrap()));
    assert_eq!(table.resolve(20), Some("127.0.0.1:5002".parse().unwrap()));
    assert!(table.resolve(0).is_none());
    assert!(table.resolve(21).is_none());
}

#[test]
fn routing_all_backends_deduplicates() {
    use rusty_modbus_gateway::config::RouteEntry;
    let addr = "127.0.0.1:5001".parse().unwrap();
    let table = RouteTable::new(vec![
        RouteEntry::new(1..=10, addr),
        RouteEntry::new(11..=20, addr),
    ]);
    let backends: Vec<_> = table.all_backends().collect();
    assert_eq!(
        backends.len(),
        1,
        "duplicate backends should be deduplicated"
    );
}

#[test]
#[should_panic(expected = "overlapping")]
fn routing_overlapping_ranges_rejected() {
    use rusty_modbus_gateway::config::RouteEntry;
    let _ = RouteTable::new(vec![
        RouteEntry::new(1..=10, "127.0.0.1:5001".parse().unwrap()),
        RouteEntry::new(5..=15, "127.0.0.1:5002".parse().unwrap()),
    ]);
}
