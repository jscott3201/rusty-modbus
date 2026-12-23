//! A synchronous store behind one lock.

use std::sync::Arc;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_core::server;
use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, CommEventCounter, CommEventLog, Destination,
    DeviceIdentification, Locked, ModbusServer, RegisterTable, Registers, RegistersMut,
    ServerConfig, Store, serve,
};
use rusty_modbus_types::{
    DiagnosticSubFunction, ExceptionCode, FunctionCode as Fc, MAX_PDU_SIZE, UnitId,
};

type Result<T = ()> = std::result::Result<T, ExceptionCode>;

/// A store with every function. It keeps a list of its calls, and its answers depend on
/// their number.
#[derive(Default)]
struct Device {
    holding: [u16; 4],
    calls: Vec<String>,
    /// Whether a write panics after its change.
    breaks: bool,
}

impl Device {
    /// Notes a call, and returns a value for its answer.
    fn note(&mut self, call: String) -> u8 {
        self.calls.push(call);
        self.calls.len().to_le_bytes()[0]
    }
}

impl Store for Device {
    fn read_bits(&mut self, table: BitTable, address: u16, mut values: BitsMut<'_>) -> Result {
        let value = self.note(format!("read_bits {table:?} {address} {values:?}"));
        for index in 0..values.len() {
            values.set(index, value >> index & 1 != 0);
        }
        Ok(())
    }

    fn read_registers(
        &mut self,
        table: RegisterTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result {
        self.note(format!("read_registers {table:?} {address} {values:?}"));
        values.copy_from_table(&self.holding, address)
    }

    fn write_bits(&mut self, address: u16, values: Bits<'_>) -> Result {
        self.note(format!("write_bits {address} {values:?}"));
        Ok(())
    }

    fn write_registers(&mut self, address: u16, values: Registers<'_>) -> Result {
        self.note(format!("write_registers {address} {values:?}"));
        values.copy_to_table(&mut self.holding, address)?;
        assert!(!self.breaks, "intentional panic of the store");
        Ok(())
    }

    fn mask_write_register(&mut self, address: u16, and_mask: u16, or_mask: u16) -> Result {
        self.note(format!("mask {address} {and_mask} {or_mask}"));
        Ok(())
    }

    fn read_write_registers(
        &mut self,
        read_address: u16,
        mut read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result {
        let value = self.note(format!(
            "read_write {read_address} {read:?} {write_address} {write:?}"
        ));
        read.set(0, value.into());
        Ok(())
    }

    fn read_exception_status(&mut self) -> Result<u8> {
        Ok(self.note(String::from("read_exception_status")))
    }

    fn diagnostics(
        &mut self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>> {
        answer[0] = self.note(format!("diagnostics {sub_function:?} {data:?}"));
        Ok(Some(2))
    }

    fn comm_event_counter(&mut self) -> Result<CommEventCounter> {
        Ok(CommEventCounter {
            status: 0xFFFF,
            event_count: self.note(String::from("comm_event_counter")).into(),
        })
    }

    fn comm_event_log(&mut self, events: &mut [u8]) -> Result<CommEventLog> {
        events[0] = self.note(String::from("comm_event_log"));
        Ok(CommEventLog {
            status: 0,
            event_count: 1,
            message_count: 2,
            len: 1,
        })
    }

    fn server_id(&mut self, answer: &mut [u8]) -> Result<usize> {
        answer[0] = self.note(String::from("server_id"));
        Ok(1)
    }

    fn read_file_record(&mut self, file: u16, record: u16, mut values: RegistersMut<'_>) -> Result {
        let value = self.note(format!("read_file_record {file} {record} {values:?}"));
        values.set(0, value.into());
        Ok(())
    }

    fn write_file_record(&mut self, file: u16, record: u16, values: Registers<'_>) -> Result {
        self.note(format!("write_file_record {file} {record} {values:?}"));
        Ok(())
    }

    fn read_fifo_queue(&mut self, address: u16, mut values: RegistersMut<'_>) -> Result<usize> {
        let value = self.note(format!("read_fifo_queue {address} {values:?}"));
        values.set(0, value.into());
        Ok(1)
    }

    fn custom_function(
        &mut self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize> {
        answer[0] = self.note(format!("custom {unit_id} {function_code} {data:?}"));
        Ok(1)
    }
}

/// Passes on each method by itself, as an enum of different stores does. It leaves out
/// `run`, so the server calls the others.
struct EachMethod(Locked<Device>);

impl AsyncStore for EachMethod {
    async fn read_bits(&self, table: BitTable, address: u16, values: BitsMut<'_>) -> Result {
        self.0.read_bits(table, address, values).await
    }

    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result {
        self.0.read_registers(table, address, values).await
    }

    async fn write_bits(&self, address: u16, values: Bits<'_>) -> Result {
        self.0.write_bits(address, values).await
    }

    async fn write_registers(&self, address: u16, values: Registers<'_>) -> Result {
        self.0.write_registers(address, values).await
    }

    async fn mask_write_register(&self, address: u16, and_mask: u16, or_mask: u16) -> Result {
        self.0.mask_write_register(address, and_mask, or_mask).await
    }

    async fn read_write_registers(
        &self,
        read_address: u16,
        read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result {
        self.0
            .read_write_registers(read_address, read, write_address, write)
            .await
    }

    async fn read_exception_status(&self) -> Result<u8> {
        self.0.read_exception_status().await
    }

    async fn diagnostics(
        &self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>> {
        self.0.diagnostics(sub_function, data, answer).await
    }

    async fn comm_event_counter(&self) -> Result<CommEventCounter> {
        self.0.comm_event_counter().await
    }

    async fn comm_event_log(&self, events: &mut [u8]) -> Result<CommEventLog> {
        self.0.comm_event_log(events).await
    }

    async fn server_id(&self, answer: &mut [u8]) -> Result<usize> {
        self.0.server_id(answer).await
    }

    async fn read_file_record(&self, file: u16, record: u16, values: RegistersMut<'_>) -> Result {
        self.0.read_file_record(file, record, values).await
    }

    async fn write_file_record(&self, file: u16, record: u16, values: Registers<'_>) -> Result {
        self.0.write_file_record(file, record, values).await
    }

    async fn read_fifo_queue(&self, address: u16, values: RegistersMut<'_>) -> Result<usize> {
        self.0.read_fifo_queue(address, values).await
    }

    async fn custom_function(
        &self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize> {
        self.0
            .custom_function(unit_id, function_code, data, answer)
            .await
    }
}

/// A valid request with this function code. A new one needs a line here to compile.
fn request(code: Fc) -> Vec<u8> {
    let data: &[u8] = match code {
        Fc::ReadCoils | Fc::ReadDiscreteInputs => &[0, 1, 0, 8],
        Fc::ReadHoldingRegisters | Fc::ReadInputRegisters => &[0, 1, 0, 2],
        Fc::WriteSingleCoil => &[0, 1, 0xFF, 0],
        Fc::WriteSingleRegister => &[0, 1, 0x12, 0x34],
        Fc::WriteMultipleCoils => &[0, 1, 0, 2, 1, 0b10],
        Fc::WriteMultipleRegisters => &[0, 1, 0, 1, 2, 0x56, 0x78],
        Fc::MaskWriteRegister => &[0, 1, 0, 0xF2, 0, 0x25],
        Fc::ReadWriteMultipleRegisters => &[0, 1, 0, 2, 0, 3, 0, 1, 2, 0x9A, 0xBC],
        Fc::ReadFileRecord => &[7, 6, 0, 1, 0, 2, 0, 3],
        Fc::WriteFileRecord => &[9, 6, 0, 1, 0, 2, 0, 1, 0xDE, 0xF0],
        Fc::ReadFifoQueue => &[0, 1],
        // Clear Counters. The core answers Return Query Data itself, if the store does not.
        Fc::Diagnostics => &[0, 0x0A, 0, 0],
        Fc::ReadExceptionStatus
        | Fc::GetCommEventCounter
        | Fc::GetCommEventLog
        | Fc::ReportServerId => &[],
        Fc::EncapsulatedInterfaceTransport => &[0x0E, 1, 0],
        Fc::Custom(_) => &[0x55],
    };
    [&[code.code()], data].concat()
}

async fn respond<S: AsyncStore>(store: &S, pdu: &[u8]) -> Vec<u8> {
    let texts = DeviceIdentification::default();
    let identification = (&texts).into();
    let mut answer = [0; MAX_PDU_SIZE];
    let reply = serve(
        store,
        pdu,
        Destination::Unit(9),
        Some(&identification),
        &mut answer,
    )
    .await
    .unwrap();
    answer[..reply.len].to_vec()
}

/// A new optional method fails here until `Locked` has it: a function that the store does
/// not get is answered with 01.
#[tokio::test]
async fn every_method_reaches_the_store() {
    let texts = DeviceIdentification::default();
    let identification = (&texts).into();
    let mut plain = Device::default();
    let locked = Locked::new(Device::default());
    let each = EachMethod(Locked::new(Device::default()));

    for code in 1..=0x7F {
        let pdu = request(Fc::from_raw(code).unwrap());
        let mut answer = [0; MAX_PDU_SIZE];
        let reply = server::serve(
            &mut plain,
            &pdu,
            Destination::Unit(9),
            Some(&identification),
            &mut answer,
        )
        .unwrap();
        assert_eq!(reply.exception, None, "{pdu:02X?}");

        let expected = &answer[..reply.len];
        assert_eq!(respond(&locked, &pdu).await, expected, "{pdu:02X?}");
        assert_eq!(respond(&each, &pdu).await, expected, "{pdu:02X?}");
    }
    assert_eq!(locked.lock().await.calls, plain.calls);
    assert_eq!(each.0.lock().await.calls, plain.calls);
}

#[tokio::test]
async fn a_request_waits_for_the_lock() {
    let store = Arc::new(Locked::new(Device::default()));
    let mut guard = store.lock().await;
    let request = tokio::spawn({
        let store = Arc::clone(&store);
        async move { respond(store.as_ref(), &[0x03, 0x00, 0x00, 0x00, 0x01]).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!request.is_finished());

    guard.holding[0] = 0x1234;
    drop(guard);
    assert_eq!(request.await.unwrap(), [0x03, 0x02, 0x12, 0x34]);
}

#[tokio::test]
async fn a_panic_in_the_store_ends_only_its_connection() {
    let store = Arc::new(Locked::new(Device {
        breaks: true,
        ..Device::default()
    }));
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, Arc::clone(&store))
        .await
        .unwrap();
    let connect = || ModbusClient::connect(server.local_addr(), ClientConfig::default());
    let (first, second) = (connect().await.unwrap(), connect().await.unwrap());

    let write = first.write_single_register(UnitId(1), 0, 0x1234).await;
    assert!(write.is_err(), "{write:?}");
    assert!(!first.is_connected());

    // The lock is free again, and the change that came before the panic stays.
    let read = second.read_holding_registers(UnitId(1), 0, 1).await;
    assert_eq!(read.unwrap(), [0x1234]);
}
