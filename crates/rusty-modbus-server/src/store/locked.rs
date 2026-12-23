//! A synchronous store behind one lock.

use rusty_modbus_core::server::{
    Access, BitTable, Bits, BitsMut, CommEventCounter, CommEventLog, Done, RegisterTable,
    Registers, RegistersMut, Store,
};
use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode};
use tokio::sync::{Mutex, MutexGuard};

use super::AsyncStore;

/// Makes an [`AsyncStore`] of a synchronous [`Store`], with one lock around it.
///
/// Requests then run one at a time, also those of different connections. That suits a store
/// that answers at once. One that waits for a device holds up every client, and is better
/// written as an [`AsyncStore`].
///
/// If the store panics, the lock is released and the connection of that request ends. The
/// other connections go on, with what the store had changed by then.
///
/// ```
/// use std::sync::Arc;
///
/// use rusty_modbus_server::{
///     BitTable, Bits, BitsMut, Locked, ModbusServer, RegisterTable, Registers, RegistersMut,
///     ServerConfig, Store,
/// };
/// use rusty_modbus_types::ExceptionCode;
///
/// /// Eight holding registers. The same type can serve requests in firmware.
/// struct Device {
///     holding: [u16; 8],
/// }
///
/// impl Store for Device {
///     fn read_registers(
///         &mut self,
///         table: RegisterTable,
///         address: u16,
///         mut values: RegistersMut<'_>,
///     ) -> Result<(), ExceptionCode> {
///         match table {
///             RegisterTable::Holding => values.copy_from_table(&self.holding, address),
///             RegisterTable::Input => Err(ExceptionCode::IllegalFunction),
///         }
///     }
///
///     fn write_registers(
///         &mut self,
///         address: u16,
///         values: Registers<'_>,
///     ) -> Result<(), ExceptionCode> {
///         values.copy_to_table(&mut self.holding, address)
///     }
///
///     fn read_bits(&mut self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
///         Err(ExceptionCode::IllegalFunction)
///     }
///
///     fn write_bits(&mut self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
///         Err(ExceptionCode::IllegalFunction)
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let device = Arc::new(Locked::new(Device { holding: [0; 8] }));
/// let config = ServerConfig {
///     listen_addr: "127.0.0.1:0".parse()?,
///     ..ServerConfig::default()
/// };
/// let server = ModbusServer::start(config, Arc::clone(&device)).await?;
///
/// // The application uses the store through the same lock.
/// device.lock().await.holding[0] = 21;
/// # server.stop().await;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Locked<S>(Mutex<S>);

impl<S> Locked<S> {
    /// Puts the lock around `store`.
    pub fn new(store: S) -> Self {
        Self(Mutex::new(store))
    }

    /// Waits for the lock, to use the store outside a request. No request runs until the
    /// guard is dropped.
    pub async fn lock(&self) -> MutexGuard<'_, S> {
        self.0.lock().await
    }
}

impl<S: Store + Send> AsyncStore for Locked<S> {
    async fn run(&self, access: Access<'_>) -> Result<Done, ExceptionCode> {
        access.run(&mut *self.lock().await)
    }

    async fn read_bits(
        &self,
        table: BitTable,
        address: u16,
        values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock().await.read_bits(table, address, values)
    }

    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock().await.read_registers(table, address, values)
    }

    async fn write_bits(&self, address: u16, values: Bits<'_>) -> Result<(), ExceptionCode> {
        self.lock().await.write_bits(address, values)
    }

    async fn write_registers(
        &self,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock().await.write_registers(address, values)
    }

    async fn mask_write_register(
        &self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        self.lock()
            .await
            .mask_write_register(address, and_mask, or_mask)
    }

    async fn read_write_registers(
        &self,
        read_address: u16,
        read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock()
            .await
            .read_write_registers(read_address, read, write_address, write)
    }

    async fn read_exception_status(&self) -> Result<u8, ExceptionCode> {
        self.lock().await.read_exception_status()
    }

    async fn diagnostics(
        &self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        self.lock().await.diagnostics(sub_function, data, answer)
    }

    async fn comm_event_counter(&self) -> Result<CommEventCounter, ExceptionCode> {
        self.lock().await.comm_event_counter()
    }

    async fn comm_event_log(&self, events: &mut [u8]) -> Result<CommEventLog, ExceptionCode> {
        self.lock().await.comm_event_log(events)
    }

    async fn server_id(&self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        self.lock().await.server_id(answer)
    }

    async fn read_file_record(
        &self,
        file: u16,
        record: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock().await.read_file_record(file, record, values)
    }

    async fn write_file_record(
        &self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.lock().await.write_file_record(file, record, values)
    }

    async fn read_fifo_queue(
        &self,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<usize, ExceptionCode> {
        self.lock().await.read_fifo_queue(address, values)
    }

    async fn custom_function(
        &self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize, ExceptionCode> {
        self.lock()
            .await
            .custom_function(unit_id, function_code, data, answer)
    }
}
