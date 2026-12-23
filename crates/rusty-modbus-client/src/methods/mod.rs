//! A method for each function that has a type in the codec.
//!
//! Each builds its request, and takes what it wants out of the answer. The core has checked by
//! then that the answer fits.

use bytes::{Buf, Bytes};
use rusty_modbus_codec::{Encode, EncodeError};
use rusty_modbus_types::{MAX_PDU_SIZE, UnitId};

use crate::client::ModbusClient;
use crate::error::ClientError;

mod coils;
mod device_id;
mod fifo;
mod file;
mod registers;

pub use device_id::DeviceIdentification;

impl ModbusClient {
    /// Encodes a request, sends it, and returns the PDU of the answer.
    async fn call(&self, unit_id: UnitId, request: &impl Encode) -> Result<Bytes, ClientError> {
        let mut pdu = [0; MAX_PDU_SIZE];
        let len = request.encode_into(&mut pdu)?;
        self.request(unit_id, &pdu[..len]).await
    }
}

/// What follows the first `header` bytes of an answer.
fn data(mut pdu: Bytes, header: usize) -> Bytes {
    pdu.advance(header.min(pdu.len()));
    pdu
}

fn registers(data: &[u8]) -> Vec<u16> {
    let (values, _) = data.as_chunks();
    values.iter().copied().map(u16::from_be_bytes).collect()
}

fn checked_byte_count(count: usize, minimum: u8, maximum: u8) -> Result<u8, EncodeError> {
    let byte_count = u8::try_from(count).ok();
    byte_count
        .filter(|count| (minimum..=maximum).contains(count))
        .ok_or(EncodeError::ByteCountOutOfRange {
            count,
            minimum: usize::from(minimum),
            maximum: usize::from(maximum),
        })
}

fn checked_quantity(len: usize, maximum: u16) -> Result<u16, EncodeError> {
    let quantity = u16::try_from(len).unwrap_or(u16::MAX);
    if (1..=maximum).contains(&quantity) {
        Ok(quantity)
    } else {
        Err(EncodeError::QuantityOutOfRange { quantity })
    }
}
