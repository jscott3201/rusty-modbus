//! What a caller asks for, and what may be sent again.

use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

use super::{Reason, SubmitError};
use crate::rtu::{LengthRule, PendingRequest};
use crate::time::Duration;

/// A request for a client to send.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Request<'a> {
    /// The unit that the request is for. The client copies the PDU.
    pub unit_id: u8,
    /// The function code and its data, 1 to 253 bytes.
    pub pdu: &'a [u8],
    /// How long the answer may take, from the end of sending. Without it, the time in the
    /// configuration of the client counts.
    pub answer_timeout: Option<Duration>,
    /// Whether the request may be sent again.
    pub repeat: Repeat,
    /// The length of the answer, for a custom function or a type of FC 0x2B other than 0x0E.
    /// RTU needs it for these. On Modbus/TCP it can be left out. If it is stated, an answer of
    /// another length fails the request. It is not used for any other function.
    pub answer_length: Option<LengthRule>,
    /// Whether a read of bits also succeeds if the answer sets bits that were not asked for.
    /// A program that passes answers on can leave that check to whoever asked.
    pub accept_unused_bits: bool,
}

impl<'a> Request<'a> {
    /// A request with no settings of its own. Set the other fields if it needs them.
    #[must_use]
    pub const fn new(unit_id: u8, pdu: &'a [u8]) -> Self {
        Self {
            unit_id,
            pdu,
            answer_timeout: None,
            repeat: Repeat::ByFunction,
            answer_length: None,
            accept_unused_bits: false,
        }
    }

    /// Whether the request changes nothing in the device, as far as anyone can tell.
    ///
    /// It is one of the reads that [`Repeat::ByFunction`] lists, or its caller said so with
    /// [`Repeat::AsRead`]. With [`Repeat::Never`], a read counts as one that changes something.
    #[must_use]
    pub fn is_read(&self) -> bool {
        match self.repeat {
            Repeat::ByFunction => matches!(Kind::of(self.pdu), Kind::Read),
            Repeat::Never => false,
            Repeat::AsRead => true,
        }
    }

    pub(super) const fn pending(&self) -> PendingRequest<'a> {
        let mut pending = PendingRequest::new(self.unit_id, self.pdu);
        pending.answer_length = self.answer_length;
        pending
    }

    /// Checks what both kinds of client check, and returns after what the request may be
    /// sent again.
    pub(super) fn check(&self, is_broadcast: bool) -> Result<Repeats, SubmitError> {
        let Some(&function_code) = self.pdu.first() else {
            return Err(SubmitError::EmptyPdu);
        };
        if self.pdu.len() > MAX_PDU_SIZE {
            let length = self.pdu.len();
            return Err(SubmitError::PduTooLong { length });
        }
        if !matches!(function_code, 1..=0x7F) {
            return Err(SubmitError::FunctionCode(function_code));
        }
        if is_broadcast
            && !matches!(
                function_code,
                0x05 | 0x06 | 0x08 | 0x0F | 0x10 | 0x15 | 0x16
            )
        {
            return Err(SubmitError::NoBroadcast { function_code });
        }
        match (self.repeat, Kind::of(self.pdu)) {
            (Repeat::Never, _) => Ok(Repeats::Never),
            (Repeat::AsRead, Kind::Write) => Err(SubmitError::NotARead { function_code }),
            (Repeat::AsRead, _) | (Repeat::ByFunction, Kind::Read) => Ok(Repeats::AfterAnyLoss),
            (Repeat::ByFunction, Kind::Write | Kind::Custom) => Ok(Repeats::AfterBusy),
        }
    }
}

/// Whether a request may be sent again.
///
/// That happens only as often as [`Retries`] allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Repeat {
    /// As its function allows.
    ///
    /// - A read is sent again after exception 0x06, after no answer, and on serial after a
    ///   frame with a wrong CRC or without a length. Reads are 0x01 to 0x04, 0x07, 0x0B,
    ///   0x0C, 0x11, 0x14, 0x18, and 0x2B with type 0x0E.
    /// - Any other function counts as a write. It is sent again only after exception 0x06,
    ///   with which the device says that it has not done it.
    #[default]
    ByFunction,
    /// Never. This is for a read that changes something, such as one that empties a queue.
    Never,
    /// Like a read. This is for a custom function that changes nothing. A standard function
    /// that writes is refused with it.
    AsRead,
}

/// How often, and how soon, a request is sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retries {
    /// The most times that one request is sent again.
    pub max: u32,
    /// The time from the end of an attempt until the request waits for its turn again.
    pub delay: Duration,
}

impl Retries {
    /// Nothing is sent again.
    pub const OFF: Self = Self {
        max: 0,
        delay: Duration::from_nanos(0),
    };
}

/// What a function does to the device.
enum Kind {
    Read,
    Write,
    Custom,
}

impl Kind {
    fn of(pdu: &[u8]) -> Self {
        match pdu {
            [0x01..=0x04 | 0x07 | 0x0B | 0x0C | 0x11 | 0x14 | 0x18, ..] | [0x2B, 0x0E, ..] => {
                Self::Read
            }
            [0x05 | 0x06 | 0x08 | 0x0F | 0x10 | 0x15..=0x17, ..] => Self::Write,
            _ => Self::Custom,
        }
    }
}

/// After which failures a request may be sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Repeats {
    Never,
    AfterBusy,
    /// Also when the answer was lost or damaged.
    AfterAnyLoss,
}

impl Repeats {
    pub(super) fn allow(self, reason: Reason) -> bool {
        match reason {
            Reason::Exception(ExceptionCode::ServerDeviceBusy) => self != Self::Never,
            Reason::NoAnswer
            | Reason::WrongCrc { .. }
            | Reason::NoLength(_)
            | Reason::Discarded(_) => self == Self::AfterAnyLoss,
            _ => false,
        }
    }
}
