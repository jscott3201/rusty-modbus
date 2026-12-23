//! Views of registers in wire order, high byte first.

use rusty_modbus_types::ExceptionCode;

/// Registers of a request, for a store to read.
#[derive(Debug, Clone, Copy)]
pub struct Registers<'a>(&'a [[u8; 2]]);

impl<'a> Registers<'a> {
    /// The registers in `bytes`, high byte first. An odd byte at the end is left out.
    #[must_use]
    pub const fn from_be_bytes(bytes: &'a [u8]) -> Self {
        Self(bytes.as_chunks().0)
    }

    /// The number of registers.
    #[must_use]
    pub const fn len(self) -> usize {
        self.0.len()
    }

    /// Whether there are no registers. The core never makes such a view.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    /// The register at `index`, or `None` past the end.
    #[must_use]
    pub fn get(self, index: usize) -> Option<u16> {
        self.0.get(index).copied().map(u16::from_be_bytes)
    }

    /// All registers in order.
    pub fn iter(self) -> impl ExactSizeIterator<Item = u16> + 'a {
        self.0.iter().copied().map(u16::from_be_bytes)
    }

    /// The registers as they are on the wire, high byte first.
    #[must_use]
    pub const fn as_be_bytes(self) -> &'a [u8] {
        self.0.as_flattened()
    }

    /// Copies all registers into `table`, from index `first` on.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionCode::IllegalDataAddress`] if the table is too short. It is
    /// not changed then.
    pub fn copy_to_table(self, table: &mut [u16], first: u16) -> Result<(), ExceptionCode> {
        let first = usize::from(first);
        let target = table
            .get_mut(first..first + self.len())
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        for (register, value) in target.iter_mut().zip(self.0) {
            *register = u16::from_be_bytes(*value);
        }
        Ok(())
    }
}

/// The place of registers in an answer, for a store to fill.
///
/// It has exactly as many registers as the request asks for. The core sets them to
/// zero first, so a register that the store leaves out is sent as 0.
#[derive(Debug)]
pub struct RegistersMut<'a>(&'a mut [[u8; 2]]);

impl<'a> RegistersMut<'a> {
    /// The registers in `bytes`, high byte first. An odd byte at the end is left out.
    #[must_use]
    pub const fn from_be_bytes(bytes: &'a mut [u8]) -> Self {
        Self(bytes.as_chunks_mut().0)
    }

    /// The number of registers.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no registers. The core never makes such a view.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Sets the register at `index`. An index past the end changes nothing.
    pub fn set(&mut self, index: usize, value: u16) {
        if let Some(register) = self.0.get_mut(index) {
            *register = value.to_be_bytes();
        }
    }

    /// The registers as they go on the wire, high byte first.
    #[must_use]
    pub const fn as_be_bytes_mut(&mut self) -> &mut [u8] {
        self.0.as_flattened_mut()
    }

    /// Fills all registers from `table`, from index `first` on.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionCode::IllegalDataAddress`] if the table is too short. Nothing
    /// is changed then.
    pub fn copy_from_table(&mut self, table: &[u16], first: u16) -> Result<(), ExceptionCode> {
        let first = usize::from(first);
        let source = table
            .get(first..first + self.len())
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        for (register, value) in self.0.iter_mut().zip(source) {
            *register = value.to_be_bytes();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn a_view_reads_the_wire_order() {
        let view = Registers::from_be_bytes(&[0x12, 0x34, 0x00, 0x05, 0xEE]);

        assert_eq!(view.len(), 2);
        assert!(!view.is_empty());
        assert_eq!(view.iter().collect::<Vec<_>>(), [0x1234, 5]);
        assert_eq!(view.get(1), Some(5));
        assert_eq!(view.get(2), None);
        assert_eq!(view.as_be_bytes(), [0x12, 0x34, 0x00, 0x05]);
        assert!(Registers::from_be_bytes(&[1]).is_empty());
    }

    #[test]
    fn a_view_writes_the_wire_order() {
        let mut bytes = [0xEE; 5];
        let mut view = RegistersMut::from_be_bytes(&mut bytes);

        assert_eq!(view.len(), 2);
        assert!(!view.is_empty());
        view.set(0, 0x1234);
        view.set(2, 0xFFFF);
        view.set(usize::MAX, 0xFFFF);
        view.as_be_bytes_mut()[3] = 0x07;
        assert_eq!(bytes, [0x12, 0x34, 0xEE, 0x07, 0xEE]);
    }

    #[test]
    fn a_range_is_copied_at_once_or_not_at_all() {
        let mut table = [1, 2, 3, 4];
        let mut bytes = [0; 4];
        let mut view = RegistersMut::from_be_bytes(&mut bytes);

        assert_eq!(view.copy_from_table(&table, 2), Ok(()));
        for first in [3, 4, u16::MAX] {
            assert_eq!(
                view.copy_from_table(&table, first),
                Err(ExceptionCode::IllegalDataAddress)
            );
        }
        assert_eq!(bytes, [0, 3, 0, 4]);

        let view = Registers::from_be_bytes(&[0, 8, 0, 9]);
        for first in [3, 4, u16::MAX] {
            assert_eq!(
                view.copy_to_table(&mut table, first),
                Err(ExceptionCode::IllegalDataAddress)
            );
        }
        assert_eq!(table, [1, 2, 3, 4]);
        assert_eq!(view.copy_to_table(&mut table, 2), Ok(()));
        assert_eq!(table, [1, 2, 8, 9]);
    }
}
