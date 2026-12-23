//! A synchronous store behind one lock.

use std::sync::Arc;
use std::time::Duration;

use rusty_modbus_server::{
    BitTable, Bits, BitsMut, Destination, Locked, RegisterTable, Registers, RegistersMut, Store,
    serve,
};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

/// Four holding registers, and two of the optional functions.
#[derive(Default)]
struct Device {
    holding: [u16; 4],
}

impl Store for Device {
    fn read_bits(&mut self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    fn read_registers(
        &mut self,
        table: RegisterTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        match table {
            RegisterTable::Holding => values.copy_from_table(&self.holding, address),
            RegisterTable::Input => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn write_bits(&mut self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    fn write_registers(
        &mut self,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        values.copy_to_table(&mut self.holding, address)
    }

    fn mask_write_register(
        &mut self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        let register = self
            .holding
            .get_mut(usize::from(address))
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        *register = (*register & and_mask) | (or_mask & !and_mask);
        Ok(())
    }

    fn read_exception_status(&mut self) -> Result<u8, ExceptionCode> {
        Ok(0x6D)
    }
}

async fn respond(store: &Locked<Device>, pdu: &[u8]) -> Vec<u8> {
    let mut answer = [0; MAX_PDU_SIZE];
    let reply = serve(store, pdu, Destination::Unit(1), None, &mut answer)
        .await
        .unwrap();
    answer[..reply.len].to_vec()
}

/// The optional functions of the store have to come through as well as the others.
#[tokio::test]
async fn every_function_of_the_store_is_served() {
    let store = Locked::new(Device::default());

    let write = [0x10, 0x00, 0x01, 0x00, 0x02, 0x04, 0x00, 0x12, 0xAB, 0xCD];
    assert_eq!(respond(&store, &write).await, write[..5]);
    let mask = [0x16, 0x00, 0x01, 0x00, 0xF2, 0x00, 0x25];
    assert_eq!(respond(&store, &mask).await, mask);
    assert_eq!(
        respond(&store, &[0x03, 0x00, 0x01, 0x00, 0x02]).await,
        [0x03, 0x04, 0x00, 0x17, 0xAB, 0xCD]
    );
    assert_eq!(respond(&store, &[0x07]).await, [0x07, 0x6D]);
    assert_eq!(store.lock().await.holding, [0, 0x17, 0xABCD, 0]);

    // What the store does not have is still 01.
    assert_eq!(respond(&store, &[0x11]).await, [0x91, 0x01]);
}

#[tokio::test]
async fn a_request_waits_for_the_lock() {
    let store = Arc::new(Locked::new(Device::default()));
    let mut guard = store.lock().await;
    let request = tokio::spawn({
        let store = Arc::clone(&store);
        async move { respond(&store, &[0x03, 0x00, 0x00, 0x00, 0x01]).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!request.is_finished());

    guard.holding[0] = 0x1234;
    drop(guard);
    assert_eq!(request.await.unwrap(), [0x03, 0x02, 0x12, 0x34]);
}
