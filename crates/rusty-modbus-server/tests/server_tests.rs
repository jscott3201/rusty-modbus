//! Integration tests for `ModbusServer` — uses `ModbusClient` to exercise the full stack.

use std::sync::Arc;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, InMemoryStore, ModbusServer, RegisterTable, Registers,
    RegistersMut, ServerConfig, StoreConfig, StoreError,
};
use rusty_modbus_types::{ExceptionCode, UnitId};

async fn start_server_with_store(
    store: Arc<InMemoryStore>,
) -> (ModbusServer<InMemoryStore>, std::net::SocketAddr) {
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

#[tokio::test]
async fn read_holding_registers() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_holding_register(0, 0x1234).unwrap();
    store.set_holding_register(1, 0x5678).unwrap();

    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    let regs = client
        .read_holding_registers(UnitId(1), 0, 2)
        .await
        .unwrap();
    assert_eq!(regs, vec![0x1234, 0x5678]);
}

#[tokio::test]
async fn read_input_registers() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_input_register(10, 0xAAAA).unwrap();

    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    let regs = client.read_input_registers(UnitId(1), 10, 1).await.unwrap();
    assert_eq!(regs, vec![0xAAAA]);
}

#[tokio::test]
async fn write_and_read_back_register() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    client
        .write_single_register(UnitId(1), 5, 0xBEEF)
        .await
        .unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 5, 1)
        .await
        .unwrap();
    assert_eq!(regs, vec![0xBEEF]);
}

#[tokio::test]
async fn write_multiple_and_read_back() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    client
        .write_multiple_registers(UnitId(1), 0, &[0x0001, 0x0002, 0x0003])
        .await
        .unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 0, 3)
        .await
        .unwrap();
    assert_eq!(regs, vec![0x0001, 0x0002, 0x0003]);
}

#[tokio::test]
async fn direct_bulk_register_write_over_store_capacity_returns_error() {
    let store = InMemoryStore::new(StoreConfig::default());
    let values = vec![0x12; 2 * 65_537];

    let result = store
        .write_registers(0, Registers::from_be_bytes(&values))
        .await;

    assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
}

#[tokio::test]
async fn direct_packed_register_write_reads_back() {
    let store = InMemoryStore::new(StoreConfig::default());
    let values = [0x12, 0x34, 0xAB, 0xCD, 0x00, 0x01];

    store
        .write_registers(10, Registers::from_be_bytes(&values))
        .await
        .unwrap();

    assert_eq!(store.holding_register(10), Ok(0x1234));
    assert_eq!(store.holding_register(11), Ok(0xABCD));
    assert_eq!(store.holding_register(12), Ok(0x0001));
}

#[tokio::test]
async fn direct_packed_holding_register_read_writes_wire_bytes() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_holding_register(10, 0x1234).unwrap();
    store.set_holding_register(11, 0xABCD).unwrap();

    let mut bytes = [0u8; 4];
    store
        .read_registers(
            RegisterTable::Holding,
            10,
            RegistersMut::from_be_bytes(&mut bytes),
        )
        .await
        .unwrap();

    assert_eq!(bytes, [0x12, 0x34, 0xAB, 0xCD]);
}

#[tokio::test]
async fn direct_packed_input_register_read_writes_wire_bytes() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_input_register(20, 0x0001).unwrap();
    store.set_input_register(21, 0xFF00).unwrap();

    let mut bytes = [0u8; 4];
    store
        .read_registers(
            RegisterTable::Input,
            20,
            RegistersMut::from_be_bytes(&mut bytes),
        )
        .await
        .unwrap();

    assert_eq!(bytes, [0x00, 0x01, 0xFF, 0x00]);
}

#[tokio::test]
async fn direct_packed_fifo_read_writes_wire_bytes_without_draining() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_fifo_queue(0x0100, vec![0x01B8, 0x1284]);

    for _ in 0..2 {
        let mut bytes = [0u8; 4];
        let count = store
            .read_fifo_queue(0x0100, RegistersMut::from_be_bytes(&mut bytes))
            .await
            .unwrap();

        assert_eq!(count, 2);
        assert_eq!(bytes, [0x01, 0xB8, 0x12, 0x84]);
    }
}

#[tokio::test]
async fn direct_fifo_read_over_spec_count_returns_the_real_count() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_fifo_queue(0x0100, vec![0x1234; 32]);
    let mut bytes = [0u8; 62];

    // The core answers a count over 31 with 03.
    let result = store
        .read_fifo_queue(0x0100, RegistersMut::from_be_bytes(&mut bytes))
        .await;

    assert_eq!(result, Ok(32));
    assert_eq!(bytes[60..], [0x12, 0x34]);
}

#[tokio::test]
async fn direct_packed_fifo_read_unknown_address_is_illegal_data_address() {
    let store = InMemoryStore::new(StoreConfig::default());
    let mut bytes = [0u8; 2];

    let result = store
        .read_fifo_queue(0x0100, RegistersMut::from_be_bytes(&mut bytes))
        .await;

    assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
}

#[tokio::test]
async fn direct_packed_file_record_read_writes_wire_bytes() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_file_record(4, 1, 0x0DFE).unwrap();
    store.set_file_record(4, 2, 0x0020).unwrap();

    let mut bytes = [0u8; 4];
    store
        .read_file_record(4, 1, RegistersMut::from_be_bytes(&mut bytes))
        .await
        .unwrap();

    assert_eq!(bytes, [0x0D, 0xFE, 0x00, 0x20]);
}

#[tokio::test]
async fn direct_packed_file_record_write_reads_back() {
    let store = InMemoryStore::new(StoreConfig::default());
    let values = [0x06, 0xAF, 0x04, 0xBE, 0x10, 0x0D];

    store
        .write_file_record(4, 7, Registers::from_be_bytes(&values))
        .await
        .unwrap();

    let mut bytes = [0u8; 6];
    store
        .read_file_record(4, 7, RegistersMut::from_be_bytes(&mut bytes))
        .await
        .unwrap();
    assert_eq!(bytes, values);
}

#[tokio::test]
async fn direct_packed_register_write_over_store_capacity_returns_error() {
    let store = InMemoryStore::new(StoreConfig::default());
    let values = [0x12, 0x34, 0x56, 0x78];

    let result = store
        .write_registers(u16::MAX, Registers::from_be_bytes(&values))
        .await;

    assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
}

#[tokio::test]
async fn read_coils() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_coil(0, true).unwrap();
    store.set_coil(1, false).unwrap();
    store.set_coil(2, true).unwrap();

    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    let coils = client.read_coils(UnitId(1), 0, 3).await.unwrap();
    assert_eq!(coils, vec![true, false, true]);
}

#[tokio::test]
async fn write_single_coil_and_read_back() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    client.write_single_coil(UnitId(1), 7, true).await.unwrap();
    let coils = client.read_coils(UnitId(1), 7, 1).await.unwrap();
    assert_eq!(coils, vec![true]);
}

#[tokio::test]
async fn direct_bulk_coil_write_over_store_capacity_returns_error() {
    let store = InMemoryStore::new(StoreConfig::default());
    let values = vec![0xFF; 65_537usize.div_ceil(8)];

    let result = store.write_bits(0, Bits::new(&values, 65_537)).await;

    assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
}

#[tokio::test]
async fn direct_packed_coil_write_reads_back() {
    let store = InMemoryStore::new(StoreConfig::default());

    store
        .write_bits(20, Bits::new(&[0b1000_0101, 0b0000_0001], 9))
        .await
        .unwrap();

    let read: Vec<bool> = (20..29)
        .map(|address| store.coil(address).unwrap())
        .collect();
    assert_eq!(
        read,
        [true, false, true, false, false, false, false, true, true]
    );
}

#[tokio::test]
async fn direct_packed_coil_write_preserves_neighbor_bits() {
    let store = InMemoryStore::new(StoreConfig::default());
    for address in [2, 12] {
        store.set_coil(address, true).unwrap();
    }

    store
        .write_bits(3, Bits::new(&[0b1000_0101, 0b0000_0001], 9))
        .await
        .unwrap();

    let read: Vec<bool> = (2..15)
        .map(|address| store.coil(address).unwrap())
        .collect();
    assert_eq!(
        read,
        [
            true,  // address 2: before the write range
            true,  // address 3
            false, // address 4
            true,  // address 5
            false, // address 6
            false, // address 7
            false, // address 8
            false, // address 9
            true,  // address 10
            true,  // address 11
            true,  // address 12: after the write range
            false, // address 13
            false, // address 14
        ]
    );
}

#[tokio::test]
async fn direct_packed_coils_support_non_byte_aligned_table_size() {
    let store = InMemoryStore::new(StoreConfig {
        coil_count: 10,
        discrete_input_count: 10,
        holding_register_count: 10,
        input_register_count: 10,
    });
    store.set_coil(9, true).unwrap();

    let mut packed = [0];
    store
        .read_bits(BitTable::Coil, 8, BitsMut::new(&mut packed, 2))
        .await
        .unwrap();

    assert_eq!(packed, [0b0000_0010]);
}

#[tokio::test]
async fn direct_packed_coil_read_writes_wire_bytes() {
    let store = InMemoryStore::new(StoreConfig::default());
    for address in [20, 22, 27, 28] {
        store.set_coil(address, true).unwrap();
    }

    let mut packed = [0, 0];
    store
        .read_bits(BitTable::Coil, 20, BitsMut::new(&mut packed, 9))
        .await
        .unwrap();

    assert_eq!(packed, [0b1000_0101, 0b0000_0001]);
}

#[tokio::test]
async fn direct_packed_discrete_input_read_writes_wire_bytes() {
    let store = InMemoryStore::new(StoreConfig::default());
    for address in [3, 4, 10, 12] {
        store.set_discrete_input(address, true).unwrap();
    }

    let mut packed = [0, 0];
    store
        .read_bits(BitTable::DiscreteInput, 3, BitsMut::new(&mut packed, 10))
        .await
        .unwrap();

    assert_eq!(packed, [0b1000_0011, 0b0000_0010]);
}

#[tokio::test]
async fn direct_packed_coil_write_over_store_capacity_returns_error() {
    let store = InMemoryStore::new(StoreConfig::default());

    let result = store
        .write_bits(u16::MAX, Bits::new(&[0b0000_0011], 2))
        .await;

    assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
}

#[tokio::test]
async fn concurrent_clients() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_holding_register(0, 0x42).unwrap();

    let (_server, addr) = start_server_with_store(store).await;

    let mut handles = Vec::new();
    for _ in 0..3 {
        let a = addr;
        handles.push(tokio::spawn(async move {
            let client = ModbusClient::connect(
                a,
                ClientConfig {
                    timeout: Duration::from_secs(2),
                    ..ClientConfig::default()
                },
            )
            .await
            .unwrap();
            client.read_holding_registers(UnitId(1), 0, 1).await
        }));
    }

    for h in handles {
        let result = h.await.unwrap().unwrap();
        assert_eq!(result, vec![0x42]);
    }
}

#[tokio::test]
async fn mask_write_register() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_holding_register(4, 0x00FF).unwrap();

    let (_server, addr) = start_server_with_store(store).await;
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();

    // (0x00FF AND 0x00F2) OR (0x0025 AND NOT(0x00F2)) = 0x00F2 | 0x0005 = 0x00F7
    // Wait: (0x00FF & 0x00F2) | (0x0025 & !0x00F2)
    // = 0x00F2 | (0x0025 & 0xFF0D) = 0x00F2 | 0x0005 = 0x00F7
    client
        .mask_write_register(UnitId(1), 4, 0x00F2, 0x0025)
        .await
        .unwrap();
    let regs = client
        .read_holding_registers(UnitId(1), 4, 1)
        .await
        .unwrap();
    assert_eq!(regs, vec![0x00F7]);
}

#[tokio::test]
async fn direct_atomic_mask_write_uses_current_value_and_spec_formula() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_holding_register(4, 0x0012).unwrap();

    store.mask_write_register(4, 0x00F2, 0x0025).await.unwrap();

    assert_eq!(store.holding_register(4), Ok(0x0017));
}

#[tokio::test]
async fn direct_atomic_mask_write_bad_address_does_not_mutate() {
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 1,
        ..StoreConfig::default()
    });
    store.set_holding_register(0, 0x1234).unwrap();

    assert_eq!(
        store.mask_write_register(1, 0x0000, 0xFFFF).await,
        Err(ExceptionCode::IllegalDataAddress)
    );

    assert_eq!(store.holding_register(0), Ok(0x1234));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_atomic_mask_writes_preserve_each_update() {
    const WORKERS: usize = u16::BITS as usize;
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let start = Arc::new(tokio::sync::Barrier::new(WORKERS + 1));
    let mut tasks = Vec::with_capacity(WORKERS);

    for bit in 0..WORKERS {
        let store = Arc::clone(&store);
        let start = Arc::clone(&start);
        tasks.push(tokio::spawn(async move {
            start.wait().await;
            let bit = 1u16 << bit;
            store.mask_write_register(0, !bit, bit).await.unwrap();
        }));
    }

    start.wait().await;
    for task in tasks {
        task.await.unwrap();
    }

    assert_eq!(store.holding_register(0), Ok(u16::MAX));
}

#[tokio::test]
async fn direct_atomic_read_write_supports_same_and_overlapping_ranges() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_holding_register(0, 0xAAAA).unwrap();
    store.set_holding_register(1, 0xBBBB).unwrap();
    store.set_holding_register(2, 0xCCCC).unwrap();

    let mut same = [0u8; 4];
    store
        .read_write_registers(
            0,
            RegistersMut::from_be_bytes(&mut same),
            0,
            Registers::from_be_bytes(&[0x11, 0x11, 0x22, 0x22]),
        )
        .await
        .unwrap();
    assert_eq!(same, [0x11, 0x11, 0x22, 0x22]);

    let mut overlapping = [0u8; 6];
    store
        .read_write_registers(
            0,
            RegistersMut::from_be_bytes(&mut overlapping),
            1,
            Registers::from_be_bytes(&[0x33, 0x33, 0x44, 0x44]),
        )
        .await
        .unwrap();
    assert_eq!(overlapping, [0x11, 0x11, 0x33, 0x33, 0x44, 0x44]);
}

#[tokio::test]
async fn direct_atomic_read_write_supports_non_overlapping_ranges() {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_holding_register(0, 0x1234).unwrap();
    store.set_holding_register(1, 0x5678).unwrap();

    let mut read = [0u8; 4];
    store
        .read_write_registers(
            0,
            RegistersMut::from_be_bytes(&mut read),
            10,
            Registers::from_be_bytes(&[0xCA, 0xFE, 0xBA, 0xBE]),
        )
        .await
        .unwrap();
    assert_eq!(read, [0x12, 0x34, 0x56, 0x78]);

    assert_eq!(store.holding_register(10), Ok(0xCAFE));
    assert_eq!(store.holding_register(11), Ok(0xBABE));
}

#[tokio::test]
async fn direct_atomic_read_write_rejects_invalid_ranges_before_mutation() {
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 4,
        ..StoreConfig::default()
    });
    store.set_holding_register(0, 0x1234).unwrap();

    let mut out = [0u8; 4];
    assert_eq!(
        store
            .read_write_registers(
                3,
                RegistersMut::from_be_bytes(&mut out),
                0,
                Registers::from_be_bytes(&[0xBE, 0xEF]),
            )
            .await,
        Err(ExceptionCode::IllegalDataAddress)
    );
    assert_eq!(store.holding_register(0), Ok(0x1234));

    assert_eq!(
        store
            .read_write_registers(
                0,
                RegistersMut::from_be_bytes(&mut out[..2]),
                3,
                Registers::from_be_bytes(&[0xBE, 0xEF, 0xCA, 0xFE]),
            )
            .await,
        Err(ExceptionCode::IllegalDataAddress)
    );
    assert_eq!(store.holding_register(0), Ok(0x1234));
    assert_eq!(store.holding_register(3), Ok(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_atomic_read_write_results_are_linearizable() {
    const WORKERS: usize = 64;
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let start = Arc::new(tokio::sync::Barrier::new(WORKERS + 1));
    let mut tasks = Vec::with_capacity(WORKERS);

    for worker in 0..WORKERS {
        let store = Arc::clone(&store);
        let start = Arc::clone(&start);
        tasks.push(tokio::spawn(async move {
            let value = if worker % 2 == 0 { 0xAAAAu16 } else { 0x5555 };
            let [hi, lo] = value.to_be_bytes();
            let write = [hi, lo, hi, lo];
            let mut read = [0u8; 4];
            start.wait().await;
            store
                .read_write_registers(
                    0,
                    RegistersMut::from_be_bytes(&mut read),
                    0,
                    Registers::from_be_bytes(&write),
                )
                .await
                .unwrap();
            (write, read)
        }));
    }

    start.wait().await;
    for task in tasks {
        let (write, read) = task.await.unwrap();
        assert_eq!(read, write);
    }

    let final_values = [0, 1].map(|address| store.holding_register(address).unwrap());
    assert!(matches!(final_values, [0xAAAA, 0xAAAA] | [0x5555, 0x5555]));
}

#[tokio::test]
async fn direct_atomic_read_write_reaches_the_last_register() {
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 4,
        ..StoreConfig::default()
    });
    store.set_holding_register(2, 0x1234).unwrap();

    let mut read = [0; 4];
    store
        .read_write_registers(
            2,
            RegistersMut::from_be_bytes(&mut read),
            3,
            Registers::from_be_bytes(&[0xBE, 0xEF]),
        )
        .await
        .unwrap();
    assert_eq!(read, [0x12, 0x34, 0xBE, 0xEF]);
}

#[tokio::test]
async fn a_write_that_does_not_fit_changes_nothing() {
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 4,
        coil_count: 12,
        ..StoreConfig::default()
    });

    for address in 0..=4 {
        let values = [0xFF; 10];
        let result = store
            .write_registers(address, Registers::from_be_bytes(&values))
            .await;
        assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
    }
    for address in 0..=12 {
        let result = store
            .write_bits(address, Bits::new(&[0xFF, 0xFF], 13))
            .await;
        assert_eq!(result, Err(ExceptionCode::IllegalDataAddress));
    }

    for address in 0..4 {
        assert_eq!(store.holding_register(address), Ok(0));
    }
    for address in 0..12 {
        assert_eq!(store.coil(address), Ok(false));
    }
}

/// Blocks of 0x00 and of 0xFF are written in turn until both readers have seen 20 changes.
/// Each block that they read has to be of one write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_sees_all_of_a_concurrent_write_or_nothing() {
    const CHANGES: usize = 20;
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));

    let readers = [true, false].map(|bits| {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            let mut block = [0; 246];
            let (mut last, mut changes) = (0, 0);
            while changes < CHANGES {
                if bits {
                    let values = BitsMut::new(&mut block, 1968);
                    store.read_bits(BitTable::Coil, 0, values).await.unwrap();
                } else {
                    let values = RegistersMut::from_be_bytes(&mut block);
                    store
                        .read_registers(RegisterTable::Holding, 0, values)
                        .await
                        .unwrap();
                }
                assert!(block.iter().all(|&byte| byte == block[0]), "{block:02X?}");
                changes += usize::from(block[0] != last);
                last = block[0];
            }
        })
    });

    while !readers.iter().all(tokio::task::JoinHandle::is_finished) {
        for value in [0xFF, 0x00] {
            let block = [value; 246];
            let registers = Registers::from_be_bytes(&block);
            store.write_registers(0, registers).await.unwrap();
            store.write_bits(0, Bits::new(&block, 1968)).await.unwrap();
        }
    }
    for reader in readers {
        reader.await.unwrap();
    }
}

#[test]
fn oversized_store_config_is_rejected_before_allocation() {
    let config = StoreConfig {
        holding_register_count: 65_537,
        ..StoreConfig::default()
    };

    let err = InMemoryStore::try_new(config).unwrap_err();
    assert_eq!(
        err,
        StoreError::TableTooLarge {
            table: "holding_registers",
            count: 65_537,
            max: 65_536,
        }
    );
}

#[test]
fn setup_write_outside_configured_table_returns_error() {
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 1,
        ..StoreConfig::default()
    });

    assert_eq!(
        store.set_holding_register(1, 0xBEEF),
        Err(StoreError::AddressOutOfRange {
            table: "holding_registers",
            address: 1,
            len: 1,
        })
    );
}

#[tokio::test]
async fn several_registers_are_set_as_a_whole_or_not_at_all() {
    type Set = fn(&InMemoryStore, u16, &[u16]) -> Result<(), StoreError>;
    let store = InMemoryStore::new(StoreConfig {
        holding_register_count: 4,
        input_register_count: 4,
        ..StoreConfig::default()
    });
    let tables: [(RegisterTable, &str, Set); 2] = [
        (
            RegisterTable::Holding,
            "holding_registers",
            InMemoryStore::set_holding_registers,
        ),
        (
            RegisterTable::Input,
            "input_registers",
            InMemoryStore::set_input_registers,
        ),
    ];
    for (table, name, set) in tables {
        let registers = async || {
            let mut bytes = [0; 8];
            let values = RegistersMut::from_be_bytes(&mut bytes);
            store.read_registers(table, 0, values).await.unwrap();
            let (registers, _) = bytes.as_chunks::<2>();
            registers
                .iter()
                .map(|it| u16::from_be_bytes(*it))
                .collect::<Vec<_>>()
        };
        set(&store, 1, &[7, 8, 9]).unwrap();
        assert_eq!(registers().await, [0, 7, 8, 9]);
        set(&store, 4, &[]).unwrap();
        for (address, values) in [(2, &[1, 2, 3][..]), (5, &[]), (u16::MAX, &[1, 2])] {
            assert_eq!(
                set(&store, address, values),
                Err(StoreError::RangeOutOfRange {
                    table: name,
                    address,
                    count: values.len(),
                    len: 4,
                })
            );
        }
        assert_eq!(registers().await, [0, 7, 8, 9]);
    }
}

/// The two threads meet anywhere, so a store that sets one register after the other nearly
/// always fails this.
#[test]
fn no_request_sees_half_of_several_registers() {
    const COUNT: usize = 125;
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let both = Arc::new(std::sync::Barrier::new(2));
    let writer = std::thread::spawn({
        let (store, both) = (Arc::clone(&store), Arc::clone(&both));
        move || {
            both.wait();
            for round in 0..20_000 {
                store.set_input_registers(0, &[round; COUNT]).unwrap();
            }
        }
    });
    both.wait();
    while !writer.is_finished() {
        let mut bytes = [0; 2 * COUNT];
        let values = RegistersMut::from_be_bytes(&mut bytes);
        let read = store.read_registers(RegisterTable::Input, 0, values);
        futures_util::FutureExt::now_or_never(read)
            .unwrap()
            .unwrap();
        let (registers, _) = bytes.as_chunks::<2>();
        assert!(registers.iter().all(|it| *it == registers[0]), "{bytes:?}");
    }
    writer.join().unwrap();
}

#[test]
fn file_setup_rejects_file_zero() {
    let store = InMemoryStore::new(StoreConfig::default());

    assert_eq!(
        store.set_file_record(0, 0, 0xBEEF),
        Err(StoreError::FileNumberOutOfRange {
            file_number: 0,
            minimum: 1,
        })
    );
}

#[test]
fn file_setup_rejects_record_outside_spec_range() {
    let store = InMemoryStore::new(StoreConfig::default());

    assert_eq!(
        store.set_file_record(1, 0x2710, 0xBEEF),
        Err(StoreError::FileRecordOutOfRange {
            record_number: 0x2710,
            maximum: 0x270F,
        })
    );
}

#[tokio::test]
async fn server_stop_rejects_new_connections() {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    let (server, addr) = start_server_with_store(store).await;

    // Verify it works.
    let client = ModbusClient::connect(addr, client_config()).await.unwrap();
    client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap();
    drop(client);

    // Stop server.
    server.stop().await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // New connection should fail.
    let result = ModbusClient::connect(
        addr,
        ClientConfig {
            timeout: Duration::from_millis(500),
            ..ClientConfig::default()
        },
    )
    .await;
    // Server either refuses the connection or the client times out.
    assert!(
        result.is_err() || {
            // If connect succeeded, a request should fail.
            let c = result.unwrap();
            c.read_holding_registers(UnitId(1), 0, 1).await.is_err()
        }
    );
}
