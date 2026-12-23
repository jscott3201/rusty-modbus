//! A server's handling of one request: check it, ask the store, write the answer.
//!
//! [`serve`] does all of it for a store that implements [`Store`]. A host that has to wait
//! for its store takes the same steps itself, with [`accept`] and [`Request`], so the
//! checks and the answers are the same.
//!
//! The module keeps nothing from one request to the next. It never allocates, and a read
//! goes straight to its place in the answer. [ADR 0013] has the reasons.
//!
//! # Unit identifiers
//!
//! The host decides which requests are for it, and says so with a [`Destination`]:
//!
//! | Unit id | On a serial line | On TCP and TLS |
//! |---|---|---|
//! | One that the host serves | [`Unit`](Destination::Unit) | [`Unit`](Destination::Unit) |
//! | 0 | [`Broadcast`](Destination::Broadcast) | `Unit` if the host has a device of its own |
//! | 255 | Do not serve it | `Unit` if the host has a device of its own |
//! | Any other | Do not serve it | Do not serve it, unless the host chooses to |
//!
//! # Example
//!
//! A device on a serial line with four holding registers. The answer needs one buffer:
//! [`serve`] writes the PDU at its place in the frame, and
//! [`rtu::encode_in_place`](crate::rtu::encode_in_place) writes the rest around it.
//!
//! ```
//! use rusty_modbus_core::rtu;
//! use rusty_modbus_core::server::{
//!     BitTable, Bits, BitsMut, Destination, RegisterTable, Registers, RegistersMut, Store, serve,
//! };
//! use rusty_modbus_types::{ExceptionCode, MAX_RTU_ADU_SIZE};
//!
//! const UNIT: u8 = 0x11;
//!
//! struct Device {
//!     holding: [u16; 4],
//! }
//!
//! impl Store for Device {
//!     fn read_registers(
//!         &mut self,
//!         table: RegisterTable,
//!         address: u16,
//!         mut values: RegistersMut<'_>,
//!     ) -> Result<(), ExceptionCode> {
//!         match table {
//!             RegisterTable::Holding => values.copy_from_table(&self.holding, address),
//!             RegisterTable::Input => Err(ExceptionCode::IllegalFunction),
//!         }
//!     }
//!
//!     fn write_registers(
//!         &mut self,
//!         address: u16,
//!         values: Registers<'_>,
//!     ) -> Result<(), ExceptionCode> {
//!         values.copy_to_table(&mut self.holding, address)
//!     }
//!
//!     // The device has no coils and no discrete inputs.
//!     fn read_bits(&mut self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
//!         Err(ExceptionCode::IllegalFunction)
//!     }
//!
//!     fn write_bits(&mut self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
//!         Err(ExceptionCode::IllegalFunction)
//!     }
//! }
//!
//! let mut device = Device { holding: [0, 0x1234, 0, 0] };
//!
//! // The UART has received a request for holding register 1.
//! let received = [UNIT, 0x03, 0x00, 0x01, 0x00, 0x01, 0xD7, 0x5A];
//! let request = rtu::check_frame(&received)?;
//! let destination = match request.unit_id {
//!     UNIT => Destination::Unit(UNIT),
//!     0 => Destination::Broadcast,
//!     _ => return Ok(()), // for another device
//! };
//!
//! let mut frame = [0; MAX_RTU_ADU_SIZE];
//! let [_, pdu @ .., _, _] = &mut frame;
//! if let Some(reply) = serve(&mut device, request.pdu, destination, None, pdu) {
//!     let len = rtu::encode_in_place(UNIT, reply.len, &mut frame)?;
//!     assert_eq!(frame[..5], [UNIT, 0x03, 0x02, 0x12, 0x34]);
//!     // Send `frame[..len]`.
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [ADR 0013]: https://github.com/jscott3201/rusty-modbus/blob/main/docs/adr/0013-server-core.md

mod access;
mod answer;
mod bits;
mod check;
mod device_id;
mod registers;
mod request;
mod store;

pub use access::{Access, Done};
pub use bits::{Bits, BitsMut};
pub use device_id::DeviceIdentification;
pub use registers::{Registers, RegistersMut};
pub use request::{Request, accept};
pub use store::{BitTable, CommEventCounter, CommEventLog, RegisterTable, Store};

use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

/// Whom a request is for. The host decides this, because the meaning of a unit id depends
/// on the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// This device, under the unit id in the request. The request is run and answered.
    ///
    /// The core does not look at the unit id. It only passes it to
    /// [`Store::custom_function`].
    Unit(u8),
    /// Every device on the line. Nothing is ever answered. Only the writes 0x05, 0x06, 0x0F,
    /// 0x10, 0x15 and 0x16, and 0x08, are run.
    Broadcast,
}

/// An answer that has been written to the start of the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reply {
    /// The size of the PDU, 1 to 253 bytes.
    pub len: usize,
    /// The exception code, if the answer is an exception.
    pub exception: Option<ExceptionCode>,
}

/// Runs one request, and writes the answer to the start of `answer`.
///
/// `pdu` starts with the function code. `None` means that nothing is to be sent. Without an
/// `identification`, 0x2B type 0x0E is answered with 01.
///
/// The request may come from anyone. It cannot make this panic, and the store sees it only
/// if it passes the checks of [`accept`].
pub fn serve<S: Store + ?Sized>(
    store: &mut S,
    pdu: &[u8],
    destination: Destination,
    identification: Option<&DeviceIdentification<'_>>,
    answer: &mut [u8; MAX_PDU_SIZE],
) -> Option<Reply> {
    let mut request = match accept(pdu, destination, answer) {
        Ok(request) => request,
        Err(reply) => return reply,
    };
    while let Some(access) = request.next_access() {
        let result = access.run(store);
        request.complete(result);
    }
    request.answer(identification)
}

/// Writes the exception for a request that the host does not run, for a reason of its own.
/// One is [`ExceptionCode::ServerDeviceBusy`].
///
/// `None` means that nothing is to be sent, because the request is a broadcast. [`accept`]
/// writes the exceptions for what it refuses itself.
#[must_use = "the answer has to be sent"]
pub fn refuse(
    pdu: &[u8],
    destination: Destination,
    code: ExceptionCode,
    answer: &mut [u8; MAX_PDU_SIZE],
) -> Option<Reply> {
    if destination == Destination::Broadcast {
        return None;
    }
    answer[0] = pdu.first().copied().unwrap_or(0) | 0x80;
    answer[1] = code.code();
    Some(Reply {
        len: 2,
        exception: Some(code),
    })
}
