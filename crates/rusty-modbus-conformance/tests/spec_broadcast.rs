//! Broadcast conformance tests.
//!
//! V1.1b3 §4: "Address 0 is used as broadcast address."
//! Broadcast writes execute on the server but produce no response.
//! Broadcast reads are undefined and should be rejected.

mod support;

use rusty_modbus_server::DeviceIdentification;
use rusty_modbus_server::store::memory::{InMemoryStore, StoreConfig};
use rusty_modbus_types::UnitId;
use std::sync::Arc;
use support::process_request;

fn store() -> Arc<InMemoryStore> {
    Arc::new(InMemoryStore::new(StoreConfig::default()))
}

#[tokio::test]
async fn broadcast_write_single_register_executes() {
    let s = store();
    // FC 06: write register 5 = 0x1234, unit_id=0 (broadcast)
    let pdu = [0x06, 0x00, 0x05, 0x12, 0x34];
    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;

    // No response for broadcast
    assert!(
        resp.is_none(),
        "broadcast write should return None (no response)"
    );

    // But the write should have executed
    assert_eq!(
        s.holding_register(5),
        Ok(0x1234),
        "broadcast write should have been executed"
    );
}

#[tokio::test]
async fn broadcast_write_single_coil_executes() {
    let s = store();
    // FC 05: write coil 10 = ON (0xFF00), unit_id=0
    let pdu = [0x05, 0x00, 0x0A, 0xFF, 0x00];
    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;

    assert!(resp.is_none());

    assert_eq!(
        s.coil(10),
        Ok(true),
        "broadcast coil write should have been executed"
    );
}

#[tokio::test]
async fn broadcast_write_multiple_registers_executes() {
    let s = store();
    // FC 10: write 2 registers at address 0 = [0xAAAA, 0xBBBB], unit_id=0
    let pdu = [0x10, 0x00, 0x00, 0x00, 0x02, 0x04, 0xAA, 0xAA, 0xBB, 0xBB];
    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;

    assert!(resp.is_none());

    assert_eq!(s.holding_register(0), Ok(0xAAAA));
    assert_eq!(s.holding_register(1), Ok(0xBBBB));
}

#[tokio::test]
async fn broadcast_mask_write_register_executes() {
    let s = store();
    s.set_holding_register(4, 0x0012).unwrap();
    let pdu = [0x16, 0x00, 0x04, 0x00, 0xF2, 0x00, 0x25];

    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;

    assert!(resp.is_none());
    assert_eq!(s.holding_register(4), Ok(0x0017));
}

#[tokio::test]
async fn broadcast_read_write_multiple_registers_does_not_access_store() {
    let s = store();
    s.set_holding_register(0, 0x1234).unwrap();
    let pdu = [
        0x17, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x02, 0xBE, 0xEF,
    ];

    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;

    assert!(resp.is_none());
    assert_eq!(s.holding_register(0), Ok(0x1234));
}

#[tokio::test]
async fn broadcast_read_returns_none() {
    let s = store();
    // FC 03: read holding registers, unit_id=0 (broadcast)
    // Per spec §4: reads to broadcast address produce no response
    let pdu = [0x03, 0x00, 0x00, 0x00, 0x01];
    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;
    assert!(resp.is_none(), "broadcast read should return None");
}

#[tokio::test]
async fn broadcast_unknown_fc_returns_none() {
    let s = store();
    // Unknown FC with broadcast — no response either
    let pdu = [0x50, 0x00, 0x00];
    let resp = process_request(
        &pdu,
        UnitId(0),
        s.as_ref(),
        &DeviceIdentification::default(),
    )
    .await;
    assert!(resp.is_none(), "broadcast unknown FC should return None");
}
