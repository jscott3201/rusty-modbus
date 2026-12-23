//! `ReadOnlyClient`, a client that cannot write.

use bytes::Bytes;
use rusty_modbus_frame::OwnedDeviceIdentification;
use rusty_modbus_frame::owned::OwnedReadFileRecordResponse;
use rusty_modbus_types::UnitId;

use crate::client::ModbusClient;
use crate::config::RequestOptions;
use crate::error::ClientError;

/// A [`ModbusClient`] that can only read, for programs that must not change a device.
///
/// It has no method that writes, none that sends a PDU of your own, and none that returns the
/// [`ModbusClient`]. So a write through it does not compile:
///
/// ```compile_fail,E0599
/// # async fn example(client: rusty_modbus_client::ReadOnlyClient) {
/// client.write_single_register(client.unit_id(), 0, 1).await;
/// # }
/// ```
///
/// It is made from a client for any kind of connection:
///
/// ```no_run
/// use rusty_modbus_client::{ClientConfig, ModbusClient, ReadOnlyClient};
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let client = ModbusClient::connect("127.0.0.1:502".parse()?, ClientConfig::default()).await?;
/// let client = ReadOnlyClient::new(client);
/// let values = client.read_holding_registers(client.unit_id(), 0, 10).await?;
/// # Ok(())
/// # }
/// ```
///
/// Clones that were made of the [`ModbusClient`] before can still write. Some devices also change
/// something when they are read, for example a register that is cleared by reading it. This type
/// cannot know that.
#[derive(Clone, Debug)]
pub struct ReadOnlyClient {
    client: ModbusClient,
}

impl ReadOnlyClient {
    /// Takes a client, and leaves only its reads.
    #[must_use]
    pub fn new(client: ModbusClient) -> Self {
        Self { client }
    }

    /// Returns a handle whose requests have these options, like [`ModbusClient::with`].
    #[must_use]
    pub fn with(&self, options: RequestOptions) -> Self {
        Self::new(self.client.with(options))
    }

    /// Whether requests can still go out, see [`ModbusClient::is_connected`].
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    /// The unit in the configuration, see [`ModbusClient::unit_id`].
    #[must_use]
    pub fn unit_id(&self) -> UnitId {
        self.client.unit_id()
    }

    /// Lets the requests on their way finish, and closes the connection, see
    /// [`ModbusClient::shutdown`].
    pub async fn shutdown(&self) {
        self.client.shutdown().await;
    }

    /// Ends every request at once, and closes the connection, see [`ModbusClient::abort`].
    pub fn abort(&self) {
        self.client.abort();
    }

    /// Read coils (FC 0x01).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_coils`].
    pub async fn read_coils(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<bool>, ClientError> {
        self.client.read_coils(unit_id, address, quantity).await
    }

    /// Read discrete inputs (FC 0x02).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_discrete_inputs`].
    pub async fn read_discrete_inputs(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<bool>, ClientError> {
        self.client
            .read_discrete_inputs(unit_id, address, quantity)
            .await
    }

    /// Read holding registers (FC 0x03).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_holding_registers`].
    pub async fn read_holding_registers(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, ClientError> {
        self.client
            .read_holding_registers(unit_id, address, quantity)
            .await
    }

    /// Read holding registers as they are in the answer, two bytes each, high byte first
    /// (FC 0x03).
    ///
    /// The bytes are not copied. They are a part of the receive buffer, which stays in memory
    /// for as long as they do.
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_holding_registers_raw`].
    pub async fn read_holding_registers_raw(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Bytes, ClientError> {
        self.client
            .read_holding_registers_raw(unit_id, address, quantity)
            .await
    }

    /// Read input registers (FC 0x04).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_input_registers`].
    pub async fn read_input_registers(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, ClientError> {
        self.client
            .read_input_registers(unit_id, address, quantity)
            .await
    }

    /// Read file records (FC 0x14). [`ModbusClient::read_file_record`] describes the argument.
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_file_record`].
    pub async fn read_file_record(
        &self,
        unit_id: UnitId,
        sub_request_data: &[u8],
    ) -> Result<OwnedReadFileRecordResponse, ClientError> {
        self.client
            .read_file_record(unit_id, sub_request_data)
            .await
    }

    /// Read FIFO queue (FC 0x18).
    ///
    /// By the specification this does not clear the queue (V1.1b3, §6.18). If your device does
    /// clear it, turn repeats off with [`Repeat::Never`](crate::Repeat::Never).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_fifo_queue`].
    pub async fn read_fifo_queue(
        &self,
        unit_id: UnitId,
        pointer_address: u16,
    ) -> Result<Vec<u16>, ClientError> {
        self.client.read_fifo_queue(unit_id, pointer_address).await
    }

    /// Read the basic device identification (FC 0x2B, MEI type 0x0E).
    ///
    /// # Errors
    ///
    /// The same as [`ModbusClient::read_device_identification`].
    pub async fn read_device_identification(
        &self,
        unit_id: UnitId,
    ) -> Result<OwnedDeviceIdentification, ClientError> {
        self.client.read_device_identification(unit_id).await
    }
}

/// Shows for each call that it compiles on a `ModbusClient` and not on a `ReadOnlyClient`.
///
/// The first half makes sure that the second fails for the right reason.
#[cfg(doctest)]
macro_rules! only_on_the_full_client {
    ($($name:ident: $call:literal,)*) => {$(
        #[doc = concat!(
            "```no_run\n",
            "# use rusty_modbus_client::{ModbusClient as Client, ReadOnlyClient as _};\n",
            "async fn test(client: Client) { let _ = client.", $call, "; }\n",
            "```\n",
            "```compile_fail,E0599\n",
            "# use rusty_modbus_client::ReadOnlyClient as Client;\n",
            "async fn test(client: Client) { let _ = client.", $call, "; }\n",
            "```\n",
        )]
        mod $name {}
    )*};
}

#[cfg(doctest)]
only_on_the_full_client! {
    write_single_coil: "write_single_coil(client.unit_id(), 0, true).await",
    write_multiple_coils: "write_multiple_coils(client.unit_id(), 0, &[true]).await",
    write_single_register: "write_single_register(client.unit_id(), 0, 1).await",
    write_multiple_registers: "write_multiple_registers(client.unit_id(), 0, &[1]).await",
    mask_write_register: "mask_write_register(client.unit_id(), 0, 1, 1).await",
    read_write_multiple_registers:
        "read_write_multiple_registers(client.unit_id(), 0, 1, 0, &[1]).await",
    write_file_record: "write_file_record(client.unit_id(), &[]).await",
    request: "request(client.unit_id(), &[6, 0, 0, 0, 1]).await",
    shutdown_and_take: "shutdown_and_take::<()>().await",
}

/// There is no way back to the full client either.
///
/// ```compile_fail,E0616
/// fn field(client: rusty_modbus_client::ReadOnlyClient) {
///     let _ = client.client;
/// }
/// ```
/// ```compile_fail,E0277
/// fn reference(client: &rusty_modbus_client::ReadOnlyClient) -> &rusty_modbus_client::ModbusClient {
///     AsRef::as_ref(client)
/// }
/// ```
/// ```compile_fail,E0277
/// fn conversion(client: rusty_modbus_client::ReadOnlyClient) -> rusty_modbus_client::ModbusClient {
///     client.into()
/// }
/// ```
#[cfg(doctest)]
mod no_way_back {}
