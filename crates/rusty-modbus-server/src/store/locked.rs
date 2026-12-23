//! A synchronous store behind one lock.

use rusty_modbus_core::server::{
    Access, BitTable, Bits, BitsMut, Done, RegisterTable, Registers, RegistersMut, Store,
};
use rusty_modbus_types::ExceptionCode;
use tokio::sync::{Mutex, MutexGuard};

use super::AsyncStore;

/// Makes an [`AsyncStore`] of a synchronous [`Store`], with one lock around it.
///
/// Requests then run one at a time, also those of different connections. That suits a store
/// that answers at once. One that waits for a device holds up every client, and is better
/// written as an [`AsyncStore`].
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

    /// Waits for the lock. No request runs until the guard is dropped.
    ///
    /// Use this to call the store as well. The server takes the lock in
    /// [`run`](AsyncStore::run), so the optional methods of [`AsyncStore`] are not passed on
    /// one by one.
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
}
