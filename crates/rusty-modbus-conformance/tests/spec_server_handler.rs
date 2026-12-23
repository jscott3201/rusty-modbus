//! Server handler conformance tests.
//!
//! Verifies that the server handler returns correct exception codes per
//! the spec state diagrams (V1.1b3 Figures 11-28).
//!
//! Key conformance requirement: when a known function code has malformed data
//! (bad quantity, bad byte count, truncated), the exception code must be
//! IllegalDataValue (0x03), NOT IllegalFunction (0x01).

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rusty_modbus_client::{
    ClientConfig, ModbusClient, SessionRetirementReason, SessionReuseVerdict,
};
use rusty_modbus_server::config::ServerConfig;
use rusty_modbus_server::store::memory::{InMemoryStore, StoreConfig};
use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, DeviceIdentification, ModbusServer, RegisterTable,
    Registers, RegistersMut,
};
use rusty_modbus_types::{ExceptionCode, UnitId};
use support::process_request;

macro_rules! required_store_methods {
    () => {
        async fn read_bits(
            &self,
            _: BitTable,
            _: u16,
            _: BitsMut<'_>,
        ) -> Result<(), ExceptionCode> {
            self.ordinary_calls.fetch_add(1, Ordering::SeqCst);
            Err(ExceptionCode::IllegalDataAddress)
        }

        async fn read_registers(
            &self,
            _: RegisterTable,
            _: u16,
            _: RegistersMut<'_>,
        ) -> Result<(), ExceptionCode> {
            self.ordinary_calls.fetch_add(1, Ordering::SeqCst);
            Err(ExceptionCode::IllegalDataAddress)
        }

        async fn write_bits(&self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
            self.ordinary_calls.fetch_add(1, Ordering::SeqCst);
            Err(ExceptionCode::IllegalDataAddress)
        }

        async fn write_registers(&self, _: u16, _: Registers<'_>) -> Result<(), ExceptionCode> {
            self.ordinary_calls.fetch_add(1, Ordering::SeqCst);
            Err(ExceptionCode::IllegalDataAddress)
        }
    };
}

#[derive(Default)]
struct LegacyStore {
    ordinary_calls: AtomicUsize,
}

impl AsyncStore for LegacyStore {
    required_store_methods!();
}

struct AtomicStore {
    ordinary_calls: AtomicUsize,
    mask_calls: AtomicUsize,
    read_write_calls: AtomicUsize,
    fills_answer: bool,
}

impl AtomicStore {
    fn new(fills_answer: bool) -> Self {
        Self {
            ordinary_calls: AtomicUsize::new(0),
            mask_calls: AtomicUsize::new(0),
            read_write_calls: AtomicUsize::new(0),
            fills_answer,
        }
    }
}

impl AsyncStore for AtomicStore {
    required_store_methods!();

    async fn mask_write_register(
        &self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        self.mask_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!((address, and_mask, or_mask), (4, 0x00F2, 0x0025));
        Ok(())
    }

    async fn read_write_registers(
        &self,
        read_address: u16,
        mut read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.read_write_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!((read_address, read.len()), (0, 1));
        assert_eq!((write_address, write.len()), (1, 1));
        assert_eq!(write.as_be_bytes(), [0x12, 0x34]);
        if self.fills_answer {
            read.set(0, 0xCAFE);
        }
        Ok(())
    }
}

const FC16_REQUEST: &[u8] = &[0x16, 0x00, 0x04, 0x00, 0xF2, 0x00, 0x25];
const FC17_REQUEST: &[u8] = &[
    0x17, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x02, 0x12, 0x34,
];

async fn start_server() -> (ModbusServer<InMemoryStore>, std::net::SocketAddr) {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store).await.unwrap();
    let addr = server.local_addr();
    (server, addr)
}

fn client_config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    }
}

/// Per spec Figure 13: FC03 with address overflow → IllegalDataAddress (0x02)
#[tokio::test]
async fn fc03_address_overflow_returns_illegal_data_address() {
    let (_server, addr) = start_server().await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    // Read 2 registers starting at 0xFFFF — overflows address space
    let result = client.read_holding_registers(UnitId(1), 0xFFFF, 2).await;

    match result {
        Err(rusty_modbus_client::ClientError::Exception(exc)) => {
            assert_eq!(
                exc.exception_code,
                ExceptionCode::IllegalDataAddress,
                "FC03 address overflow should return IllegalDataAddress (0x02)"
            );
        }
        other => panic!("expected Exception, got {other:?}"),
    }
}

/// Per spec Figure 13: FC03 with valid quantity but address out of store range
#[tokio::test]
async fn fc03_address_beyond_store_returns_illegal_data_address() {
    let store = Arc::new(InMemoryStore::new(StoreConfig {
        holding_register_count: 100,
        ..StoreConfig::default()
    }));
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store).await.unwrap();
    let addr = server.local_addr();

    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    // Read 1 register at address 100 — store only has 100 registers (0-99)
    let result = client.read_holding_registers(UnitId(1), 100, 1).await;

    match result {
        Err(rusty_modbus_client::ClientError::Exception(exc)) => {
            assert_eq!(
                exc.exception_code,
                ExceptionCode::IllegalDataAddress,
                "FC03 address beyond store should return IllegalDataAddress (0x02)"
            );
        }
        other => panic!("expected Exception, got {other:?}"),
    }
}

/// Mask write algorithm verification per spec §6.16
#[tokio::test]
async fn fc16_mask_write_algorithm() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    // Set register 4 to 0x0012 (spec example value)
    store.set_holding_register(4, 0x0012).unwrap();

    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store.clone()).await.unwrap();
    let addr = server.local_addr();

    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    // Spec §6.16 example: AND=0x00F2, OR=0x0025
    // Result = (0x0012 AND 0x00F2) OR (0x0025 AND NOT(0x00F2))
    //        = 0x0012 OR (0x0025 AND 0xFF0D)
    //        = 0x0012 OR 0x0005
    //        = 0x0017
    client
        .mask_write_register(UnitId(1), 4, 0x00F2, 0x0025)
        .await
        .unwrap();

    let regs = client
        .read_holding_registers(UnitId(1), 4, 1)
        .await
        .unwrap();
    assert_eq!(
        regs,
        vec![0x0017],
        "mask write result should be 0x0017 per spec §6.16"
    );
}

/// FC17: Write executes before read per spec §6.17
#[tokio::test]
async fn fc17_write_before_read() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store).await.unwrap();
    let addr = server.local_addr();

    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    let regs = client
        .read_write_multiple_registers(UnitId(1), 0, 1, 0, &[0xBEEF])
        .await
        .unwrap();
    assert_eq!(regs, vec![0xBEEF]);
}

#[tokio::test]
async fn compound_operations_fail_closed_for_legacy_stores() {
    let store = LegacyStore::default();
    let device_id = DeviceIdentification::default();

    let fc16 = process_request(FC16_REQUEST, UnitId(1), &store, &device_id)
        .await
        .unwrap();
    let fc17 = process_request(FC17_REQUEST, UnitId(1), &store, &device_id)
        .await
        .unwrap();

    assert_eq!(fc16, [0x96, 0x01]);
    assert_eq!(fc17, [0x97, 0x01]);
    assert_eq!(store.ordinary_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn capable_compound_hooks_are_called_once() {
    let store = AtomicStore::new(true);
    let device_id = DeviceIdentification::default();

    let fc16 = process_request(FC16_REQUEST, UnitId(1), &store, &device_id)
        .await
        .unwrap();
    let fc17 = process_request(FC17_REQUEST, UnitId(1), &store, &device_id)
        .await
        .unwrap();

    assert_eq!(fc16, FC16_REQUEST);
    assert_eq!(fc17, [0x17, 0x02, 0xCA, 0xFE]);
    assert_eq!(store.mask_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.read_write_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.ordinary_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn fc17_sends_zeros_for_registers_that_the_store_leaves_out() {
    let store = AtomicStore::new(false);
    let response = process_request(
        FC17_REQUEST,
        UnitId(1),
        &store,
        &DeviceIdentification::default(),
    )
    .await
    .unwrap();

    assert_eq!(response, [0x17, 0x02, 0x00, 0x00]);
    assert_eq!(store.read_write_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.ordinary_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn malformed_compound_requests_do_not_invoke_atomic_hooks() {
    let store = AtomicStore::new(true);
    let device_id = DeviceIdentification::default();

    let fc16 = process_request(&FC16_REQUEST[..6], UnitId(1), &store, &device_id)
        .await
        .unwrap();
    let fc17 = process_request(&FC17_REQUEST[..11], UnitId(1), &store, &device_id)
        .await
        .unwrap();

    assert_eq!(fc16, [0x96, 0x03]);
    assert_eq!(fc17, [0x97, 0x03]);
    assert_eq!(store.mask_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.read_write_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.ordinary_calls.load(Ordering::SeqCst), 0);
}

/// Coil bit-packing: write then read back, verify LSB-first packing
#[tokio::test]
async fn coil_bit_packing_round_trip() {
    let (_server, addr) = start_server().await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    // Write 10 coils with known pattern
    let values = vec![
        true, false, true, true, false, false, true, true, false, true,
    ];
    client
        .write_multiple_coils(UnitId(1), 0, &values)
        .await
        .unwrap();

    let read_back = client.read_coils(UnitId(1), 0, 10).await.unwrap();
    assert_eq!(
        read_back, values,
        "coil round-trip should preserve bit pattern"
    );
}

/// The client sends a write to unit 0 as a broadcast. A server on TCP runs it, and answers.
#[tokio::test]
async fn a_client_write_to_unit_0_is_run_and_answered() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store.clone()).await.unwrap();
    let client = ModbusClient::connect(server.local_addr(), client_config())
        .await
        .unwrap();

    client
        .write_single_register(UnitId(0), 5, 0x1234)
        .await
        .unwrap();

    // The answer to this read comes after the one to the write.
    let read = client.read_holding_registers(UnitId(1), 5, 1).await;
    assert_eq!(read.unwrap(), [0x1234]);
    assert_eq!(store.holding_register(5), Ok(0x1234));

    // The client did not expect the answer to the write, so a pool does not take this
    // connection back.
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::UnknownOrDuplicateResponse)
    );
}
