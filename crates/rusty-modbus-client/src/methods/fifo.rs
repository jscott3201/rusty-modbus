//! The FIFO queue: FC 0x18.

use rusty_modbus_codec::request::ReadFifoQueueRequest;
use rusty_modbus_types::{Address, UnitId};

use crate::client::ModbusClient;
use crate::error::ClientError;
use crate::methods::{data, registers};

impl ModbusClient {
    /// Read FIFO queue (FC 0x18).
    ///
    /// Returns the registers of the queue at this pointer address, of which there are at most
    /// 31 (V1.1b3, §6.18). If reading empties the queue of a device, turn repeats off with
    /// [`Repeat::Never`](crate::Repeat::Never).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_fifo_queue(
        &self,
        unit_id: UnitId,
        pointer_address: u16,
    ) -> Result<Vec<u16>, ClientError> {
        let request = ReadFifoQueueRequest {
            fifo_pointer_address: Address(pointer_address),
        };
        let answer = self.call(unit_id, &request).await?;
        // The byte count and the number of registers come first, two bytes each.
        Ok(registers(&data(answer, 5)))
    }
}
