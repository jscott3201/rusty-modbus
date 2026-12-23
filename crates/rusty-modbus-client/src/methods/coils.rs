//! Coils and discrete inputs: FC 0x01, 0x02, 0x05 and 0x0F.

use rusty_modbus_codec::request::{
    ReadCoilsRequest, ReadDiscreteInputsRequest, WriteMultipleCoilsRequest, WriteSingleCoilRequest,
};
use rusty_modbus_types::{Address, CoilValue, MAX_WRITE_COILS, Quantity, UnitId};

use crate::client::ModbusClient;
use crate::error::ClientError;
use crate::methods::{checked_byte_count, checked_quantity, data};

fn bits(data: &[u8], quantity: u16) -> Vec<bool> {
    let bits = data
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| byte >> bit & 1 == 1));
    bits.take(usize::from(quantity)).collect()
}

impl ModbusClient {
    /// Read coils (FC 0x01).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_coils(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<bool>, ClientError> {
        let request = ReadCoilsRequest {
            address: Address(address),
            quantity: Quantity(quantity),
        };
        let answer = self.call(unit_id, &request).await?;
        Ok(bits(&data(answer, 2), quantity))
    }

    /// Read discrete inputs (FC 0x02).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_discrete_inputs(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<bool>, ClientError> {
        let request = ReadDiscreteInputsRequest {
            address: Address(address),
            quantity: Quantity(quantity),
        };
        let answer = self.call(unit_id, &request).await?;
        Ok(bits(&data(answer, 2), quantity))
    }

    /// Write a single coil (FC 0x05).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn write_single_coil(
        &self,
        unit_id: UnitId,
        address: u16,
        value: bool,
    ) -> Result<(), ClientError> {
        let request = WriteSingleCoilRequest {
            address: Address(address),
            value: CoilValue::from_bool(value),
        };
        self.call(unit_id, &request).await?;
        Ok(())
    }

    /// Write multiple coils (FC 0x0F).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn write_multiple_coils(
        &self,
        unit_id: UnitId,
        address: u16,
        values: &[bool],
    ) -> Result<(), ClientError> {
        let quantity = checked_quantity(values.len(), MAX_WRITE_COILS)?;
        let mut packed = [0; MAX_WRITE_COILS.div_ceil(8) as usize];
        for (byte, values) in packed.iter_mut().zip(values.chunks(8)) {
            for (bit, &value) in values.iter().enumerate() {
                *byte |= u8::from(value) << bit;
            }
        }
        let bytes = values.len().div_ceil(8);

        let request = WriteMultipleCoilsRequest {
            address: Address(address),
            quantity: Quantity(quantity),
            byte_count: checked_byte_count(bytes, 1, u8::MAX)?,
            coil_values: &packed[..bytes],
        };
        self.call(unit_id, &request).await?;
        Ok(())
    }
}
