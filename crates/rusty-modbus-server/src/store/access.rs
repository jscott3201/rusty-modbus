//! The asynchronous form of the core's `Store`.

use std::future::Future;

use rusty_modbus_core::server::{
    Access, BitTable, Bits, BitsMut, CommEventCounter, CommEventLog, Destination,
    DeviceIdentification, Done, RegisterTable, Registers, RegistersMut, Reply,
};
use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode, MAX_PDU_SIZE};

use crate::serve::serve;

/// The data of a unit, for a server that can wait for it.
///
/// The first four methods hold the data tables. The others are optional and answer 01,
/// [`ExceptionCode::IllegalFunction`], unless the store has them. An implementation can write
/// each one as an `async fn`.
///
/// An error is sent as the exception code of the answer. A store that does not have an
/// address returns [`ExceptionCode::IllegalDataAddress`].
///
/// Before it calls, the server has checked all that is the same for every device: the length
/// of the request, its counts and address ranges, and the value of 0x05. The rest is for the
/// store to check: whether it has an address, which register values it takes, and the data of
/// a diagnostic or custom function.
///
/// Values to fill in are zero at first, and what the store leaves out is sent as zero.
///
/// This is [`Store`](crate::Store) with `&self` and `async`. [`Locked`](crate::Locked) makes
/// an asynchronous store of a synchronous one.
///
/// # Calls at the same time
///
/// The requests of one connection run one after the other. Those of different connections run
/// at the same time, so a call that waits does not hold up the other connections. The store
/// has to order the calls where that matters.
///
/// # Calls that do not finish
///
/// If the server is dropped, or does not stop in time, it drops the future of a call that
/// still waits. A store that must not be left with half a change makes the change after its
/// last `await`. A change that is made stays, also if its answer cannot be sent.
pub trait AsyncStore: Send + Sync {
    /// Reads coils or discrete inputs from `address` on (0x01, 0x02).
    fn read_bits(
        &self,
        table: BitTable,
        address: u16,
        values: BitsMut<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send;

    /// Reads holding or input registers from `address` on (0x03, 0x04).
    fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send;

    /// Writes coils from `address` on (0x05, 0x0F).
    ///
    /// The store checks the whole range before it changes anything.
    fn write_bits(
        &self,
        address: u16,
        values: Bits<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send;

    /// Writes holding registers from `address` on (0x06, 0x10).
    ///
    /// The store checks the whole range before it changes anything.
    fn write_registers(
        &self,
        address: u16,
        values: Registers<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send;

    /// Changes single bits of one holding register (0x16).
    ///
    /// The new value is `(value & and_mask) | (or_mask & !and_mask)`. Nothing else may
    /// change the register between the read and the write. The server does not build this
    /// from the other methods, because it cannot promise that.
    fn mask_write_register(
        &self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send {
        let _ = (address, and_mask, or_mask);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Writes holding registers, and then reads some, as one operation (0x17).
    ///
    /// The store checks both ranges before it changes anything. They may overlap, and the
    /// read then sees the new values. Nothing else may change the registers in between.
    fn read_write_registers(
        &self,
        read_address: u16,
        read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send {
        let _ = (read_address, read, write_address, write);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Reads the eight exception status bits (0x07).
    fn read_exception_status(&self) -> impl Future<Output = Result<u8, ExceptionCode>> + Send {
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Runs a diagnostic sub-function (0x08).
    ///
    /// `data` has exactly 2 bytes, or any even number for
    /// [`DiagnosticSubFunction::ReturnQueryData`]. The server does not look at its value.
    /// Some sub-functions allow only certain values (V1.1b3, §6.8.1), and the store returns
    /// [`ExceptionCode::IllegalDataValue`] for another one.
    ///
    /// Writes the data of the answer to the start of `answer`, which has 250 bytes, and
    /// returns its length, which has to follow the same rule as that of `data`, or the answer
    /// is 04. `None` means that no answer is due, as for
    /// [`DiagnosticSubFunction::ForceListenOnlyMode`].
    ///
    /// If this returns 01 for [`DiagnosticSubFunction::ReturnQueryData`], the server sends
    /// the data back.
    fn diagnostics(
        &self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> impl Future<Output = Result<Option<usize>, ExceptionCode>> + Send {
        let _ = (sub_function, data, answer);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Reads the counter of communication events (0x0B).
    fn comm_event_counter(
        &self,
    ) -> impl Future<Output = Result<CommEventCounter, ExceptionCode>> + Send {
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Reads the log of communication events (0x0C).
    ///
    /// Writes the events, newest first, to the start of `events`, which has 64 bytes.
    fn comm_event_log(
        &self,
        events: &mut [u8],
    ) -> impl Future<Output = Result<CommEventLog, ExceptionCode>> + Send {
        let _ = events;
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Describes the server (0x11).
    ///
    /// Writes the server id, the run indicator and any other data to the start of
    /// `answer`, which has 251 bytes, and returns the length.
    fn server_id(
        &self,
        answer: &mut [u8],
    ) -> impl Future<Output = Result<usize, ExceptionCode>> + Send {
        let _ = answer;
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Reads one group of file records (0x14). `record` is the first one.
    ///
    /// A request can have several groups. The server calls this for each in turn, until one
    /// fails.
    fn read_file_record(
        &self,
        file: u16,
        record: u16,
        values: RegistersMut<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send {
        let _ = (file, record, values);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Writes one group of file records (0x15). `record` is the first one.
    ///
    /// A request can have several groups. The server calls this for each in turn, until one
    /// fails. The groups before that stay written.
    fn write_file_record(
        &self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> impl Future<Output = Result<(), ExceptionCode>> + Send {
        let _ = (file, record, values);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Reads a queue without emptying it (0x18). `address` is that of its pointer.
    ///
    /// Writes the oldest register first, and returns the number of registers in the queue.
    /// `values` has room for 31. A longer queue cannot be sent and is answered with 03.
    fn read_fifo_queue(
        &self,
        address: u16,
        values: RegistersMut<'_>,
    ) -> impl Future<Output = Result<usize, ExceptionCode>> + Send {
        let _ = (address, values);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Runs a function that the specification does not define.
    ///
    /// `unit_id` is the one in the request, which can be 0 or 255 for the device itself.
    /// `data` is what follows the function code in the request. Writes what follows it in
    /// the answer to the start of `answer`, which has 252 bytes, and returns the length.
    fn custom_function(
        &self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> impl Future<Output = Result<usize, ExceptionCode>> + Send {
        let _ = (unit_id, function_code, data, answer);
        async { Err(ExceptionCode::IllegalFunction) }
    }

    /// Does one access, and returns what to report to the core.
    ///
    /// [`serve`] calls only this method, and this one calls the one that belongs to the
    /// access. A store that only passes requests on, such as an enum of other stores, can
    /// implement this one and leave out the optional ones. It has to pass on
    /// [`Self::respond`] too, because the server begins there. Otherwise that of the other
    /// store never runs, and with it is lost what it does before or after [`serve`].
    fn run(&self, access: Access<'_>) -> impl Future<Output = Result<Done, ExceptionCode>> + Send {
        async move {
            Ok(match access {
                Access::ReadBits {
                    table,
                    address,
                    values,
                } => {
                    self.read_bits(table, address, values).await?;
                    Done::Completed
                }
                Access::ReadRegisters {
                    table,
                    address,
                    values,
                } => {
                    self.read_registers(table, address, values).await?;
                    Done::Completed
                }
                Access::WriteBits { address, values } => {
                    self.write_bits(address, values).await?;
                    Done::Completed
                }
                Access::WriteRegisters { address, values } => {
                    self.write_registers(address, values).await?;
                    Done::Completed
                }
                Access::MaskWriteRegister {
                    address,
                    and_mask,
                    or_mask,
                } => {
                    self.mask_write_register(address, and_mask, or_mask).await?;
                    Done::Completed
                }
                Access::ReadWriteRegisters {
                    read_address,
                    read,
                    write_address,
                    write,
                } => {
                    self.read_write_registers(read_address, read, write_address, write)
                        .await?;
                    Done::Completed
                }
                Access::ReadExceptionStatus => {
                    Done::ExceptionStatus(self.read_exception_status().await?)
                }
                Access::Diagnostics {
                    sub_function,
                    data,
                    answer,
                } => self
                    .diagnostics(sub_function, data, answer)
                    .await?
                    .map_or(Done::NoAnswer, Done::Length),
                Access::CommEventCounter => {
                    Done::CommEventCounter(self.comm_event_counter().await?)
                }
                Access::CommEventLog { events } => {
                    Done::CommEventLog(self.comm_event_log(events).await?)
                }
                Access::ServerId { answer } => Done::Length(self.server_id(answer).await?),
                Access::ReadFileRecord {
                    file,
                    record,
                    values,
                } => {
                    self.read_file_record(file, record, values).await?;
                    Done::Completed
                }
                Access::WriteFileRecord {
                    file,
                    record,
                    values,
                } => {
                    self.write_file_record(file, record, values).await?;
                    Done::Completed
                }
                Access::ReadFifoQueue { address, values } => {
                    Done::RegisterCount(self.read_fifo_queue(address, values).await?)
                }
                Access::CustomFunction {
                    unit_id,
                    function_code,
                    data,
                    answer,
                } => Done::Length(
                    self.custom_function(unit_id, function_code, data, answer)
                        .await?,
                ),
            })
        }
    }

    /// Runs one request, and writes the answer to the start of `answer`.
    ///
    /// The server calls this once for each request to the unit, also for those that never
    /// reach the other methods: the ones that [`serve`] refuses, and Read Device
    /// Identification. `None` means that nothing is sent, and the connection goes on. If the
    /// length in the [`Reply`] is 0 or more than 253, the server sends 04 instead.
    ///
    /// This calls [`serve`], which is right for nearly every store. A store can put
    /// something before or after that, or answer with an exception through [`refuse`]. The
    /// simulator does so to make a unit slow or silent. The parameters are those of
    /// [`serve`].
    ///
    /// [`refuse`]: rusty_modbus_core::server::refuse
    fn respond(
        &self,
        pdu: &[u8],
        destination: Destination,
        identification: Option<&DeviceIdentification<'_>>,
        answer: &mut [u8; MAX_PDU_SIZE],
    ) -> impl Future<Output = Option<Reply>> + Send {
        serve(self, pdu, destination, identification, answer)
    }
}
