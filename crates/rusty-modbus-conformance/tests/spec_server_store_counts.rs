//! What the server sends when a store fills in too little or too much.
//!
//! A read gets a view with exactly as many values as the request asks for, so the
//! length of the answer never depends on the store. Values that the store leaves out are
//! zero, and it cannot write past the end.

mod support;

use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, DeviceIdentification, RegisterTable, Registers,
    RegistersMut,
};
use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode, UnitId};
use support::process_request;

const UNIT: UnitId = UnitId(1);

/// Fills in `count` values, however many the request asks for.
struct BadCountStore {
    count: usize,
}

impl BadCountStore {
    fn new(count: usize) -> Self {
        Self { count }
    }

    fn fill(&self, mut values: RegistersMut<'_>, value: u16) {
        for index in 0..self.count {
            values.set(index, value);
        }
    }
}

impl AsyncStore for BadCountStore {
    async fn read_bits(
        &self,
        _: BitTable,
        _: u16,
        mut values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        for index in 0..self.count {
            values.set(index, true);
        }
        Ok(())
    }

    async fn read_registers(
        &self,
        table: RegisterTable,
        _: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        let value = match table {
            RegisterTable::Holding => 0x1234,
            RegisterTable::Input => 0x5678,
        };
        self.fill(values, value);
        Ok(())
    }

    async fn write_bits(&self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Ok(())
    }

    async fn write_registers(&self, _: u16, _: Registers<'_>) -> Result<(), ExceptionCode> {
        Ok(())
    }

    async fn read_write_registers(
        &self,
        _: u16,
        read: RegistersMut<'_>,
        _: u16,
        _: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.fill(read, 0x1234);
        Ok(())
    }

    async fn read_file_record(
        &self,
        _: u16,
        _: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.fill(values, 0x9ABC);
        Ok(())
    }

    async fn server_id(&self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        answer[0] = 0x42;
        Ok(self.count)
    }

    async fn diagnostics(
        &self,
        _: DiagnosticSubFunction,
        _: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        answer[..2].copy_from_slice(&[0x12, 0x34]);
        Ok(Some(self.count))
    }
}

async fn respond(store: &BadCountStore, pdu: &[u8]) -> Vec<u8> {
    process_request(pdu, UNIT, store, &DeviceIdentification::default())
        .await
        .expect("non-broadcast request should respond")
}

#[tokio::test]
async fn register_read_partial_fill_sends_zeros() {
    assert_eq!(
        respond(&BadCountStore::new(1), &[0x03, 0x00, 0x00, 0x00, 0x02]).await,
        vec![0x03, 0x04, 0x12, 0x34, 0x00, 0x00]
    );
}

#[tokio::test]
async fn input_register_read_partial_fill_sends_zeros() {
    assert_eq!(
        respond(&BadCountStore::new(1), &[0x04, 0x00, 0x00, 0x00, 0x02]).await,
        vec![0x04, 0x04, 0x56, 0x78, 0x00, 0x00]
    );
}

#[tokio::test]
async fn register_read_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(126), &[0x03, 0x00, 0x00, 0x00, 0x02]).await,
        vec![0x03, 0x04, 0x12, 0x34, 0x12, 0x34]
    );
}

#[tokio::test]
async fn register_read_small_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(3), &[0x03, 0x00, 0x00, 0x00, 0x02]).await,
        vec![0x03, 0x04, 0x12, 0x34, 0x12, 0x34]
    );
}

#[tokio::test]
async fn input_register_read_small_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(3), &[0x04, 0x00, 0x00, 0x00, 0x02]).await,
        vec![0x04, 0x04, 0x56, 0x78, 0x56, 0x78]
    );
}

#[tokio::test]
async fn coil_read_partial_fill_sends_zeros() {
    assert_eq!(
        respond(&BadCountStore::new(1), &[0x01, 0x00, 0x00, 0x00, 0x08]).await,
        vec![0x01, 0x01, 0x01]
    );
}

#[tokio::test]
async fn coil_read_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(2001), &[0x01, 0x00, 0x00, 0x00, 0x08]).await,
        vec![0x01, 0x01, 0xFF]
    );
}

#[tokio::test]
async fn coil_read_small_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(9), &[0x01, 0x00, 0x00, 0x00, 0x08]).await,
        vec![0x01, 0x01, 0xFF]
    );
}

#[tokio::test]
async fn discrete_input_read_partial_fill_sends_zeros() {
    assert_eq!(
        respond(&BadCountStore::new(1), &[0x02, 0x00, 0x00, 0x00, 0x08]).await,
        vec![0x02, 0x01, 0x01]
    );
}

#[tokio::test]
async fn discrete_input_read_small_overfill_does_not_change_the_length() {
    assert_eq!(
        respond(&BadCountStore::new(9), &[0x02, 0x00, 0x00, 0x00, 0x08]).await,
        vec![0x02, 0x01, 0xFF]
    );
}

#[tokio::test]
async fn read_write_multiple_partial_fill_sends_zeros() {
    let req = [
        0x17, // FC17
        0x00, 0x00, // read address
        0x00, 0x02, // read quantity
        0x00, 0x00, // write address
        0x00, 0x01, // write quantity
        0x02, // write byte count
        0xAA, 0xAA,
    ];
    assert_eq!(
        respond(&BadCountStore::new(1), &req).await,
        vec![0x17, 0x04, 0x12, 0x34, 0x00, 0x00]
    );
}

#[tokio::test]
async fn read_write_multiple_overfill_does_not_change_the_length() {
    let req = [
        0x17, // FC17
        0x00, 0x00, // read address
        0x00, 0x02, // read quantity
        0x00, 0x00, // write address
        0x00, 0x01, // write quantity
        0x02, // write byte count
        0xAA, 0xAA,
    ];
    assert_eq!(
        respond(&BadCountStore::new(3), &req).await,
        vec![0x17, 0x04, 0x12, 0x34, 0x12, 0x34]
    );
}

#[tokio::test]
async fn file_record_partial_fill_sends_zeros() {
    let req = [0x14, 0x07, 0x06, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02];
    assert_eq!(
        respond(&BadCountStore::new(1), &req).await,
        vec![0x14, 0x06, 0x05, 0x06, 0x9A, 0xBC, 0x00, 0x00]
    );
}

#[tokio::test]
async fn report_server_id_partial_fill_sends_zeros() {
    assert_eq!(
        respond(&BadCountStore::new(2), &[0x11]).await,
        vec![0x11, 0x02, 0x42, 0x00]
    );
}

#[tokio::test]
async fn diagnostics_odd_length_is_server_device_failure() {
    assert_eq!(
        respond(&BadCountStore::new(1), &[0x08, 0x00, 0x00]).await,
        vec![0x88, 0x04]
    );
}
