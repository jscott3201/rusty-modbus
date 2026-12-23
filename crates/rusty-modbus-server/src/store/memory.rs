//! In-memory data store backed by flat arrays with `RwLock` protection.

use std::collections::HashMap;

use parking_lot::RwLock;
use rusty_modbus_core::server::{BitTable, Bits, BitsMut, RegisterTable, Registers, RegistersMut};
use rusty_modbus_types::ExceptionCode;

use super::AsyncStore;

/// Maximum number of entries in any Modbus data table.
pub const MAX_TABLE_SIZE: usize = 65_536;

/// The first file number (V1.1b3, §6.14).
const MIN_FILE_NUMBER: u16 = 1;
/// The last record number in a file.
const MAX_RECORD_NUMBER: u16 = 0x270F;

/// Configuration for the in-memory data store.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// Number of coils (address space size). Default: 65536.
    pub coil_count: usize,
    /// Number of discrete inputs. Default: 65536.
    pub discrete_input_count: usize,
    /// Number of holding registers. Default: 65536.
    pub holding_register_count: usize,
    /// Number of input registers. Default: 65536.
    pub input_register_count: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            coil_count: 65536,
            discrete_input_count: 65536,
            holding_register_count: 65536,
            input_register_count: 65536,
        }
    }
}

impl StoreConfig {
    /// Validate configured table sizes before allocating backing vectors.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::TableTooLarge`] if any table exceeds the 16-bit
    /// Modbus address space.
    pub fn validate(&self) -> Result<(), StoreError> {
        validate_table_size("coils", self.coil_count)?;
        validate_table_size("discrete_inputs", self.discrete_input_count)?;
        validate_table_size("holding_registers", self.holding_register_count)?;
        validate_table_size("input_registers", self.input_register_count)?;
        Ok(())
    }
}

/// Errors produced by in-memory store configuration and setup helpers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// A configured table has more entries than Modbus can address.
    #[error("{table} table size {count} exceeds Modbus address space ({max})")]
    TableTooLarge {
        /// Table name.
        table: &'static str,
        /// Requested item count.
        count: usize,
        /// Maximum supported item count.
        max: usize,
    },
    /// A setup helper addressed outside the configured table.
    #[error("{table} address {address} is outside configured table size {len}")]
    AddressOutOfRange {
        /// Table name.
        table: &'static str,
        /// Requested Modbus address.
        address: u16,
        /// Configured table length.
        len: usize,
    },
    /// A setup helper addressed a range that goes past the end of the configured table.
    #[error("{count} {table} from address {address} on go past configured table size {len}")]
    RangeOutOfRange {
        /// Table name.
        table: &'static str,
        /// The first Modbus address of the range.
        address: u16,
        /// The number of addresses.
        count: usize,
        /// Configured table length.
        len: usize,
    },
    /// A setup helper used file number 0, which is outside the Modbus range.
    #[error("file number {file_number} is outside Modbus file range ({minimum}..=65535)")]
    FileNumberOutOfRange {
        /// Requested file number.
        file_number: u16,
        /// Minimum valid file number.
        minimum: u16,
    },
    /// A setup helper used a file record outside the 10,000-record file range.
    #[error("file record {record_number} is outside Modbus file record range (0..={maximum})")]
    FileRecordOutOfRange {
        /// Requested record number.
        record_number: u16,
        /// Maximum valid record number.
        maximum: u16,
    },
}

/// Bits, eight to a byte, lowest first.
struct PackedBits {
    bytes: Vec<u8>,
    len: usize,
}

impl PackedBits {
    fn new(len: usize) -> Self {
        Self {
            bytes: vec![0; len.div_ceil(8)],
            len,
        }
    }

    fn view(&self) -> Bits<'_> {
        Bits::new(&self.bytes, self.len)
    }

    fn view_mut(&mut self) -> BitsMut<'_> {
        BitsMut::new(&mut self.bytes, self.len)
    }
}

/// In-memory data store using flat tables with `RwLock` protection.
pub struct InMemoryStore {
    coils: RwLock<PackedBits>,
    discrete_inputs: RwLock<PackedBits>,
    holding_registers: RwLock<Vec<u16>>,
    input_registers: RwLock<Vec<u16>>,
    /// File records keyed by file number; each `Vec<u16>` is indexed by record
    /// number (FC 0x14 / 0x15). Files grow lazily on write.
    files: RwLock<HashMap<u16, Vec<u16>>>,
    /// FIFO queues keyed by pointer address (FC 0x18).
    fifo_queues: RwLock<HashMap<u16, Vec<u16>>>,
    /// Eight exception-status coils packed into one byte (FC 0x07).
    exception_status: RwLock<u8>,
    /// Device-specific server-identification blob (FC 0x11).
    server_id: RwLock<Vec<u8>>,
}

impl InMemoryStore {
    /// Create a new in-memory store with the given address space sizes.
    ///
    /// # Panics
    ///
    /// Panics if any table size exceeds the 16-bit Modbus address space. Use
    /// [`Self::try_new`] to handle invalid configuration without panicking.
    #[must_use]
    pub fn new(config: StoreConfig) -> Self {
        Self::try_new(config).expect("StoreConfig should fit the Modbus address space")
    }

    /// Create a new in-memory store with checked address-space sizes.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::TableTooLarge`] if any table size exceeds 65,536.
    pub fn try_new(config: StoreConfig) -> Result<Self, StoreError> {
        config.validate()?;
        Ok(Self {
            coils: RwLock::new(PackedBits::new(config.coil_count)),
            discrete_inputs: RwLock::new(PackedBits::new(config.discrete_input_count)),
            holding_registers: RwLock::new(vec![0u16; config.holding_register_count]),
            input_registers: RwLock::new(vec![0u16; config.input_register_count]),
            files: RwLock::new(HashMap::new()),
            fifo_queues: RwLock::new(HashMap::new()),
            exception_status: RwLock::new(0),
            server_id: RwLock::new(b"rusty-modbus\xFF".to_vec()),
        })
    }

    /// Direct write to an input register (for application-level updates).
    ///
    /// Use [`Self::set_input_registers`] for a value of several registers. With one call for
    /// each of them, a request can come in between and read half of the new value.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured input-register table.
    pub fn set_input_register(&self, address: u16, value: u16) -> Result<(), StoreError> {
        let mut regs = self.input_registers.write();
        let index = check_setup_address("input_registers", address, regs.len())?;
        regs[index] = value;
        Ok(())
    }

    /// Direct write to the input registers from `address` on, in one step.
    ///
    /// A request sees either all of the new values or none.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::RangeOutOfRange`] if the range does not fit in the configured
    /// input-register table. Nothing changes then.
    pub fn set_input_registers(&self, address: u16, values: &[u16]) -> Result<(), StoreError> {
        let mut regs = self.input_registers.write();
        set_range("input_registers", &mut regs, address, values)
    }

    /// Direct write to a discrete input (for application-level updates).
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured discrete-input table.
    pub fn set_discrete_input(&self, address: u16, value: bool) -> Result<(), StoreError> {
        let mut inputs = self.discrete_inputs.write();
        let index = check_setup_address("discrete_inputs", address, inputs.len)?;
        inputs.view_mut().set(index, value);
        Ok(())
    }

    /// Direct write to a holding register (for test setup).
    ///
    /// Use [`Self::set_holding_registers`] for a value of several registers. With one call
    /// for each of them, a request can come in between and read half of the new value.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured holding-register table.
    pub fn set_holding_register(&self, address: u16, value: u16) -> Result<(), StoreError> {
        let mut regs = self.holding_registers.write();
        let index = check_setup_address("holding_registers", address, regs.len())?;
        regs[index] = value;
        Ok(())
    }

    /// Direct write to the holding registers from `address` on, in one step.
    ///
    /// A request sees either all of the new values or none.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::RangeOutOfRange`] if the range does not fit in the configured
    /// holding-register table. Nothing changes then.
    pub fn set_holding_registers(&self, address: u16, values: &[u16]) -> Result<(), StoreError> {
        let mut regs = self.holding_registers.write();
        set_range("holding_registers", &mut regs, address, values)
    }

    /// Direct write to a coil (for test setup).
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured coil table.
    pub fn set_coil(&self, address: u16, value: bool) -> Result<(), StoreError> {
        let mut coils = self.coils.write();
        let index = check_setup_address("coils", address, coils.len)?;
        coils.view_mut().set(index, value);
        Ok(())
    }

    /// Reads a holding register, for example to see what a client wrote.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured holding-register table.
    pub fn holding_register(&self, address: u16) -> Result<u16, StoreError> {
        let regs = self.holding_registers.read();
        let index = check_setup_address("holding_registers", address, regs.len())?;
        Ok(regs[index])
    }

    /// Reads a coil, for example to see what a client wrote.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::AddressOutOfRange`] if `address` is outside the
    /// configured coil table.
    pub fn coil(&self, address: u16) -> Result<bool, StoreError> {
        let coils = self.coils.read();
        let index = check_setup_address("coils", address, coils.len)?;
        Ok(coils.view().get(index).unwrap_or(false))
    }

    /// Seed a single file-record register (for test/app setup). The file and
    /// record grow lazily so sparse records can be set in any order.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if the file or record number is outside the
    /// Modbus file-record address space.
    pub fn set_file_record(
        &self,
        file_number: u16,
        record_number: u16,
        value: u16,
    ) -> Result<(), StoreError> {
        check_setup_file_record(file_number, record_number)?;
        let mut files = self.files.write();
        let file = files.entry(file_number).or_default();
        let idx = usize::from(record_number);
        if idx >= file.len() {
            file.resize(idx + 1, 0);
        }
        file[idx] = value;
        Ok(())
    }

    /// Seed a FIFO queue at `address` with `values` (for test/app setup).
    pub fn set_fifo_queue(&self, address: u16, values: Vec<u16>) {
        self.fifo_queues.write().insert(address, values);
    }

    /// Set the eight exception-status coils (FC 0x07) as one packed byte.
    pub fn set_exception_status(&self, status: u8) {
        *self.exception_status.write() = status;
    }

    /// Set the device-specific server-identification blob (FC 0x11).
    pub fn set_server_id(&self, data: Vec<u8>) {
        *self.server_id.write() = data;
    }
}

impl std::fmt::Debug for InMemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemoryStore")
            .field("coils", &self.coils.read().len)
            .field("holding_registers", &self.holding_registers.read().len())
            .finish_non_exhaustive()
    }
}

fn validate_table_size(table: &'static str, count: usize) -> Result<(), StoreError> {
    if count > MAX_TABLE_SIZE {
        return Err(StoreError::TableTooLarge {
            table,
            count,
            max: MAX_TABLE_SIZE,
        });
    }
    Ok(())
}

fn check_setup_address(table: &'static str, address: u16, len: usize) -> Result<usize, StoreError> {
    let index = usize::from(address);
    if index >= len {
        return Err(StoreError::AddressOutOfRange {
            table,
            address,
            len,
        });
    }
    Ok(index)
}

fn set_range(
    name: &'static str,
    table: &mut [u16],
    address: u16,
    values: &[u16],
) -> Result<(), StoreError> {
    let start = usize::from(address);
    let len = table.len();
    table
        .get_mut(start..start + values.len())
        .ok_or(StoreError::RangeOutOfRange {
            table: name,
            address,
            count: values.len(),
            len,
        })?
        .copy_from_slice(values);
    Ok(())
}

fn check_setup_file_record(file_number: u16, record_number: u16) -> Result<(), StoreError> {
    if file_number < MIN_FILE_NUMBER {
        return Err(StoreError::FileNumberOutOfRange {
            file_number,
            minimum: MIN_FILE_NUMBER,
        });
    }
    if record_number > MAX_RECORD_NUMBER {
        return Err(StoreError::FileRecordOutOfRange {
            record_number,
            maximum: MAX_RECORD_NUMBER,
        });
    }
    Ok(())
}

/// Each method takes one lock once, so a request sees no half of another one.
#[expect(
    clippy::unused_async_trait_impl,
    reason = "each call must run when its future is awaited, not when the future is made"
)]
impl AsyncStore for InMemoryStore {
    async fn read_bits(
        &self,
        table: BitTable,
        address: u16,
        mut values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        let table = match table {
            BitTable::Coil => &self.coils,
            BitTable::DiscreteInput => &self.discrete_inputs,
        };
        values.copy_from_table(table.read().view(), address)
    }

    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        let table = match table {
            RegisterTable::Holding => &self.holding_registers,
            RegisterTable::Input => &self.input_registers,
        };
        values.copy_from_table(&table.read(), address)
    }

    async fn write_bits(&self, address: u16, values: Bits<'_>) -> Result<(), ExceptionCode> {
        values.copy_to_table(&mut self.coils.write().view_mut(), address)
    }

    async fn write_registers(
        &self,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        values.copy_to_table(&mut self.holding_registers.write(), address)
    }

    async fn mask_write_register(
        &self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        let mut table = self.holding_registers.write();
        let register = table
            .get_mut(usize::from(address))
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        *register = (*register & and_mask) | (or_mask & !and_mask);
        Ok(())
    }

    async fn read_write_registers(
        &self,
        read_address: u16,
        mut read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        let mut table = self.holding_registers.write();
        // The read comes after the write, but its range has to be right before that.
        if usize::from(read_address) + read.len() > table.len() {
            return Err(ExceptionCode::IllegalDataAddress);
        }
        write.copy_to_table(&mut table, write_address)?;
        read.copy_from_table(&table, read_address)
    }

    async fn read_exception_status(&self) -> Result<u8, ExceptionCode> {
        Ok(*self.exception_status.read())
    }

    async fn server_id(&self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        let server_id = self.server_id.read();
        answer
            .get_mut(..server_id.len())
            .ok_or(ExceptionCode::ServerDeviceFailure)?
            .copy_from_slice(&server_id);
        Ok(server_id.len())
    }

    async fn read_file_record(
        &self,
        file: u16,
        record: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        let files = self.files.read();
        let file = files.get(&file).ok_or(ExceptionCode::IllegalDataAddress)?;
        values.copy_from_table(file, record)
    }

    /// A file is made, or made longer, by the write that needs it.
    async fn write_file_record(
        &self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        let mut files = self.files.write();
        let file = files.entry(file).or_default();
        let end = usize::from(record) + values.len();
        if end > file.len() {
            file.resize(end, 0);
        }
        values.copy_to_table(file, record)
    }

    async fn read_fifo_queue(
        &self,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<usize, ExceptionCode> {
        let queues = self.fifo_queues.read();
        let queue = queues
            .get(&address)
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        for (index, &value) in queue.iter().enumerate().take(values.len()) {
            values.set(index, value);
        }
        Ok(queue.len())
    }
}
