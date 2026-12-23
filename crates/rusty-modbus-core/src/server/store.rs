//! What a server needs from the data behind it.

use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode};

use super::{Bits, BitsMut, Registers, RegistersMut};

/// The data of a server, for [`serve`](super::serve).
///
/// The first four methods hold the data tables. The others are optional and answer 01,
/// [`ExceptionCode::IllegalFunction`], unless the store has them.
///
/// An error is sent as the exception code of the answer. A store that does not have an
/// address returns [`ExceptionCode::IllegalDataAddress`].
///
/// Before it calls, the core has checked all that is the same for every device: the length
/// of the request, its counts and address ranges, and the value of 0x05. The rest is for
/// the store to check: whether it has an address, which register values it takes, and the
/// data of a diagnostic or custom function.
///
/// Values to fill in are zero at first, and what the store leaves out is sent as zero.
#[expect(
    clippy::missing_errors_doc,
    reason = "the trait says it once for all methods"
)]
pub trait Store {
    /// Reads coils or discrete inputs from `address` on (0x01, 0x02).
    fn read_bits(
        &mut self,
        table: BitTable,
        address: u16,
        values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode>;

    /// Reads holding or input registers from `address` on (0x03, 0x04).
    fn read_registers(
        &mut self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode>;

    /// Writes coils from `address` on (0x05, 0x0F).
    ///
    /// The store checks the whole range before it changes anything.
    fn write_bits(&mut self, address: u16, values: Bits<'_>) -> Result<(), ExceptionCode>;

    /// Writes holding registers from `address` on (0x06, 0x10).
    ///
    /// The store checks the whole range before it changes anything.
    fn write_registers(&mut self, address: u16, values: Registers<'_>)
    -> Result<(), ExceptionCode>;

    /// Changes single bits of one holding register (0x16).
    ///
    /// The new value is `(value & and_mask) | (or_mask & !and_mask)`. Nothing else may
    /// change the register between the read and the write. The core does not build this
    /// from the other methods, because it cannot promise that.
    fn mask_write_register(
        &mut self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        let _ = (address, and_mask, or_mask);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Writes holding registers, and then reads some, as one operation (0x17).
    ///
    /// The store checks both ranges before it changes anything. They may overlap, and the
    /// read then sees the new values. Nothing else may change the registers in between.
    fn read_write_registers(
        &mut self,
        read_address: u16,
        read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        let _ = (read_address, read, write_address, write);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Reads the eight exception status bits (0x07).
    fn read_exception_status(&mut self) -> Result<u8, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Runs a diagnostic sub-function (0x08).
    ///
    /// `data` has exactly 2 bytes, or any even number for
    /// [`DiagnosticSubFunction::ReturnQueryData`]. The core does not look at its value. Some
    /// sub-functions allow only certain values (V1.1b3, §6.8.1), and the store returns
    /// [`ExceptionCode::IllegalDataValue`] for another one.
    ///
    /// Writes the data of the answer to the start of `answer`, which has 250 bytes, and
    /// returns its length, which has to follow the same rule as that of `data`, or the answer
    /// is 04. `None` means that no answer is due, as for
    /// [`DiagnosticSubFunction::ForceListenOnlyMode`].
    ///
    /// If this returns 01 for [`DiagnosticSubFunction::ReturnQueryData`], the core sends
    /// the data back.
    fn diagnostics(
        &mut self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        let _ = (sub_function, data, answer);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Reads the counter of communication events (0x0B).
    fn comm_event_counter(&mut self) -> Result<CommEventCounter, ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    /// Reads the log of communication events (0x0C).
    ///
    /// Writes the events, newest first, to the start of `events`, which has 64 bytes.
    fn comm_event_log(&mut self, events: &mut [u8]) -> Result<CommEventLog, ExceptionCode> {
        let _ = events;
        Err(ExceptionCode::IllegalFunction)
    }

    /// Describes the server (0x11).
    ///
    /// Writes the server id, the run indicator and any other data to the start of
    /// `answer`, which has 251 bytes, and returns the length.
    fn server_id(&mut self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        let _ = answer;
        Err(ExceptionCode::IllegalFunction)
    }

    /// Reads one group of file records (0x14). `record` is the first one.
    ///
    /// A request can have several groups. The core calls this for each in turn, until one
    /// fails.
    fn read_file_record(
        &mut self,
        file: u16,
        record: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        let _ = (file, record, values);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Writes one group of file records (0x15). `record` is the first one.
    ///
    /// A request can have several groups. The core calls this for each in turn, until one
    /// fails. The groups before that stay written.
    fn write_file_record(
        &mut self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        let _ = (file, record, values);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Reads a queue without emptying it (0x18). `address` is that of its pointer.
    ///
    /// Writes the oldest register first, and returns the number of registers in the queue.
    /// `values` has room for 31. A longer queue cannot be sent and is answered with 03.
    fn read_fifo_queue(
        &mut self,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<usize, ExceptionCode> {
        let _ = (address, values);
        Err(ExceptionCode::IllegalFunction)
    }

    /// Runs a function that the specification does not define.
    ///
    /// `data` is what follows the function code in the request. Writes what follows it in
    /// the answer to the start of `answer`, which has 252 bytes, and returns the length.
    /// It is not called for a broadcast.
    fn custom_function(
        &mut self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize, ExceptionCode> {
        let _ = (unit_id, function_code, data, answer);
        Err(ExceptionCode::IllegalFunction)
    }
}

/// Which bits a request reads. Writes are always to coils.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BitTable {
    /// The coils, which a client can also write (0x01).
    Coil,
    /// The discrete inputs (0x02).
    DiscreteInput,
}

/// Which registers a request reads. Writes are always to holding registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisterTable {
    /// The holding registers, which a client can also write (0x03).
    Holding,
    /// The input registers (0x04).
    Input,
}

/// The answer to 0x0B.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommEventCounter {
    /// 0xFFFF while a program command is still running, or else 0.
    pub status: u16,
    /// The number of events.
    pub event_count: u16,
}

/// The answer to 0x0C, without the events themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommEventLog {
    /// 0xFFFF while a program command is still running, or else 0.
    pub status: u16,
    /// The number of events, as in [`CommEventCounter`].
    pub event_count: u16,
    /// The number of messages that the server has handled.
    pub message_count: u16,
    /// The number of event bytes that the store has written, 0 to 64.
    pub len: usize,
}
