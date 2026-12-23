//! Registers: FC 0x03, 0x04, 0x06, 0x10, 0x16 and 0x17.

use bytes::Bytes;
use rusty_modbus_codec::EncodeError;
use rusty_modbus_codec::request::{
    MaskWriteRegisterRequest, ReadHoldingRegistersRequest, ReadInputRegistersRequest,
    ReadWriteMultipleRegistersRequest, WriteMultipleRegistersRequest, WriteSingleRegisterRequest,
};
use rusty_modbus_types::{Address, MAX_RW_WRITE_REGISTERS, MAX_WRITE_REGISTERS, Quantity, UnitId};

use crate::client::ModbusClient;
use crate::error::ClientError;
use crate::methods::{checked_byte_count, checked_quantity, data, registers};

const MAX_BYTES: usize = 2 * MAX_WRITE_REGISTERS as usize;

/// Registers as a write request has them.
struct Values {
    quantity: u16,
    byte_count: u8,
    bytes: [u8; MAX_BYTES],
}

impl Values {
    fn new(values: &[u16], maximum: u16) -> Result<Self, EncodeError> {
        let quantity = checked_quantity(values.len(), maximum)?;
        let mut bytes = [0; MAX_BYTES];
        for (bytes, value) in bytes.as_chunks_mut().0.iter_mut().zip(values) {
            *bytes = value.to_be_bytes();
        }
        Ok(Self {
            quantity,
            byte_count: checked_byte_count(2 * values.len(), 2, u8::MAX)?,
            bytes,
        })
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.byte_count)]
    }
}

impl ModbusClient {
    /// Read holding registers (FC 0x03).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_holding_registers(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, ClientError> {
        let values = self
            .read_holding_registers_raw(unit_id, address, quantity)
            .await?;
        Ok(registers(&values))
    }

    /// Read holding registers as they are in the answer, two bytes each, high byte first
    /// (FC 0x03).
    ///
    /// The bytes are not copied. They are a part of the receive buffer, which stays in memory
    /// for as long as they do.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_holding_registers_raw(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Bytes, ClientError> {
        let request = ReadHoldingRegistersRequest {
            address: Address(address),
            quantity: Quantity(quantity),
        };
        let answer = self.call(unit_id, &request).await?;
        Ok(data(answer, 2))
    }

    /// Read input registers (FC 0x04).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_input_registers(
        &self,
        unit_id: UnitId,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, ClientError> {
        let request = ReadInputRegistersRequest {
            address: Address(address),
            quantity: Quantity(quantity),
        };
        let answer = self.call(unit_id, &request).await?;
        Ok(registers(&data(answer, 2)))
    }

    /// Write a single register (FC 0x06).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn write_single_register(
        &self,
        unit_id: UnitId,
        address: u16,
        value: u16,
    ) -> Result<(), ClientError> {
        let request = WriteSingleRegisterRequest {
            address: Address(address),
            value,
        };
        self.call(unit_id, &request).await?;
        Ok(())
    }

    /// Write multiple registers (FC 0x10).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn write_multiple_registers(
        &self,
        unit_id: UnitId,
        address: u16,
        values: &[u16],
    ) -> Result<(), ClientError> {
        let values = Values::new(values, MAX_WRITE_REGISTERS)?;
        let request = WriteMultipleRegistersRequest {
            address: Address(address),
            quantity: Quantity(values.quantity),
            byte_count: values.byte_count,
            register_values: values.bytes(),
        };
        self.call(unit_id, &request).await?;
        Ok(())
    }

    /// Mask write register (FC 0x16).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn mask_write_register(
        &self,
        unit_id: UnitId,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ClientError> {
        let request = MaskWriteRegisterRequest {
            address: Address(address),
            and_mask,
            or_mask,
        };
        self.call(unit_id, &request).await?;
        Ok(())
    }

    /// Write and read multiple registers in one request (FC 0x17).
    ///
    /// The device writes before it reads (V1.1b3, §6.17).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn read_write_multiple_registers(
        &self,
        unit_id: UnitId,
        read_address: u16,
        read_quantity: u16,
        write_address: u16,
        write_values: &[u16],
    ) -> Result<Vec<u16>, ClientError> {
        let values = Values::new(write_values, MAX_RW_WRITE_REGISTERS)?;
        let request = ReadWriteMultipleRegistersRequest {
            read_address: Address(read_address),
            read_quantity: Quantity(read_quantity),
            write_address: Address(write_address),
            write_quantity: Quantity(values.quantity),
            write_byte_count: values.byte_count,
            write_register_values: values.bytes(),
        };
        let answer = self.call(unit_id, &request).await?;
        Ok(registers(&data(answer, 2)))
    }
}
