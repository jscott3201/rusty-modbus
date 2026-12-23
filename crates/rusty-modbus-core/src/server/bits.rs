//! Views of bits in wire order: eight to a byte, lowest first.

use rusty_modbus_types::ExceptionCode;

/// Bits of a request for a store to read, or a table of bits in a store.
///
/// The unused bits of the last byte are never seen.
#[derive(Debug, Clone, Copy)]
pub struct Bits<'a> {
    /// Just the bytes that `len` bits need.
    bytes: &'a [u8],
    len: usize,
}

impl<'a> Bits<'a> {
    /// The first `len` bits of `bytes`, or all of them if there are fewer.
    #[must_use]
    pub fn new(bytes: &'a [u8], len: usize) -> Self {
        let len = len.min(bytes.len().saturating_mul(8));
        Self {
            bytes: &bytes[..len.div_ceil(8)],
            len,
        }
    }

    /// One bit, as FC 0x05 writes it.
    pub(super) const fn single(value: bool) -> Self {
        Self {
            bytes: if value { &[1] } else { &[0] },
            len: 1,
        }
    }

    /// The number of bits.
    #[must_use]
    pub const fn len(self) -> usize {
        self.len
    }

    /// Whether there are no bits. The core never makes such a view.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// The bit at `index`, or `None` past the end.
    #[must_use]
    pub fn get(self, index: usize) -> Option<bool> {
        (index < self.len).then(|| self.eight_from(index) & 1 != 0)
    }

    /// All bits in order.
    pub fn iter(self) -> impl ExactSizeIterator<Item = bool> + 'a {
        (0..self.len).map(move |index| self.eight_from(index) & 1 != 0)
    }

    /// Copies all bits into `table`, from index `first` on. The other bits of the table
    /// stay as they are.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionCode::IllegalDataAddress`] if the table is too short. It is
    /// not changed then.
    pub fn copy_to_table(self, table: &mut BitsMut<'_>, first: u16) -> Result<(), ExceptionCode> {
        let first = check_range(first, self.len, table.len)?;
        for (start, &byte) in (0..self.len).step_by(8).zip(self.bytes) {
            table.replace(first + start, used_bits(self.len - start), byte);
        }
        Ok(())
    }

    /// The bit at `index` and the seven after it, lowest first.
    fn eight_from(self, index: usize) -> u8 {
        let byte = |at: usize| self.bytes.get(at).copied().unwrap_or(0);
        let two = u16::from_le_bytes([byte(index / 8), byte(index / 8 + 1)]);
        (two >> (index % 8)).to_le_bytes()[0]
    }
}

/// The place of bits in an answer for a store to fill, or a table of bits in a store.
///
/// In an answer it has exactly as many bits as the request asks for. The core sets them
/// to zero first, so a bit that the store leaves out is sent as 0. The unused bits of the
/// last byte are never changed.
#[derive(Debug)]
pub struct BitsMut<'a> {
    /// Just the bytes that `len` bits need.
    bytes: &'a mut [u8],
    len: usize,
}

impl<'a> BitsMut<'a> {
    /// The first `len` bits of `bytes`, or all of them if there are fewer.
    #[must_use]
    pub fn new(bytes: &'a mut [u8], len: usize) -> Self {
        let len = len.min(bytes.len().saturating_mul(8));
        Self {
            bytes: &mut bytes[..len.div_ceil(8)],
            len,
        }
    }

    /// The number of bits.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether there are no bits. The core never makes such a view.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Sets the bit at `index`. An index past the end changes nothing.
    pub fn set(&mut self, index: usize, value: bool) {
        if index < self.len {
            self.replace(index, 1, u8::from(value));
        }
    }

    /// Fills all bits from `table`, from index `first` on.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionCode::IllegalDataAddress`] if the table is too short. Nothing
    /// is changed then.
    pub fn copy_from_table(&mut self, table: Bits<'_>, first: u16) -> Result<(), ExceptionCode> {
        let first = check_range(first, self.len, table.len)?;
        for (start, byte) in (0..self.len).step_by(8).zip(&mut *self.bytes) {
            let mask = used_bits(self.len - start);
            *byte = (*byte & !mask) | (table.eight_from(first + start) & mask);
        }
        Ok(())
    }

    /// Replaces the bits that are set in `mask`, which counts from the bit at `index`.
    fn replace(&mut self, index: usize, mask: u8, value: u8) {
        let shift = index % 8;
        let [low_mask, high_mask] = (u16::from(mask) << shift).to_le_bytes();
        let [low, high] = (u16::from(value) << shift).to_le_bytes();
        let two = self.bytes.iter_mut().skip(index / 8);
        for (byte, (mask, value)) in two.zip([(low_mask, low), (high_mask, high)]) {
            *byte = (*byte & !mask) | (value & mask);
        }
    }
}

/// Returns `first` as an index, if `len` bits from there on are in the table.
fn check_range(first: u16, len: usize, table_len: usize) -> Result<usize, ExceptionCode> {
    let first = usize::from(first);
    match table_len.checked_sub(first) {
        Some(rest) if len <= rest => Ok(first),
        _ => Err(ExceptionCode::IllegalDataAddress),
    }
}

/// The bits of a byte that are used if `left` bits are still to come.
const fn used_bits(left: usize) -> u8 {
    if left < 8 { (1 << left) - 1 } else { 0xFF }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    const ADDRESS_ERROR: Result<(), ExceptionCode> = Err(ExceptionCode::IllegalDataAddress);

    #[test]
    fn a_view_reads_the_wire_order() {
        let view = Bits::new(&[0b1000_0001, 0b1111_1110, 0xFF], 10);

        let expected = [
            true, false, false, false, false, false, false, true, false, true,
        ];
        assert_eq!(view.len(), 10);
        assert!(!view.is_empty());
        assert_eq!(view.iter().collect::<Vec<_>>(), expected);
        assert_eq!(view.get(9), Some(true));
        assert_eq!(view.get(10), None);
        assert_eq!(view.get(usize::MAX), None);
        assert!(Bits::single(true).iter().eq([true]));
        assert!(Bits::single(false).iter().eq([false]));
    }

    #[test]
    fn a_view_is_not_longer_than_its_bytes() {
        assert_eq!(Bits::new(&[0xFF], 9).len(), 8);
        assert_eq!(BitsMut::new(&mut [0xFF], 9).len(), 8);
        assert!(Bits::new(&[], 1).is_empty());
        assert!(BitsMut::new(&mut [], 1).is_empty());
    }

    #[test]
    fn setting_changes_only_its_bit() {
        let mut bytes = [0b0101_0101, 0b1010_1010];
        let mut view = BitsMut::new(&mut bytes, 11);

        view.set(1, true);
        view.set(2, false);
        view.set(8, true);
        view.set(11, false);
        view.set(usize::MAX, true);
        assert_eq!(bytes, [0b0101_0011, 0b1010_1011]);
    }

    /// Compares with one bit at a time, for every offset and length in 40 bits.
    #[test]
    fn a_range_is_copied_at_once_or_not_at_all() {
        const SOURCE: [u8; 5] = [0b1011_0010, 0b0111_0001, 0b1100_1010, 0b0001_1101, 0x5A];
        let bit = |bytes: &[u8], index: usize| bytes[index / 8] >> (index % 8) & 1;

        for table_len in [37, 40] {
            for len in 1..=table_len {
                for first in 0..=table_len {
                    let fits = first + len <= table_len;
                    let result = if fits { Ok(()) } else { ADDRESS_ERROR };
                    let at = u16::try_from(first).unwrap();

                    // Bits outside the copy are set in the first round, clear in the second.
                    for around in [0xFF, 0x00] {
                        let mut read = [around; 5];
                        let table = Bits::new(&SOURCE, table_len);
                        assert_eq!(
                            BitsMut::new(&mut read, len).copy_from_table(table, at),
                            result
                        );
                        let mut written = [around; 5];
                        let mut table = BitsMut::new(&mut written, table_len);
                        assert_eq!(
                            Bits::new(&SOURCE, len).copy_to_table(&mut table, at),
                            result
                        );

                        for index in 0..40 {
                            let expected = if fits && index < len {
                                bit(&SOURCE, first + index)
                            } else {
                                around & 1
                            };
                            assert_eq!(bit(&read, index), expected);
                            let expected = if fits && (first..first + len).contains(&index) {
                                bit(&SOURCE, index - first)
                            } else {
                                around & 1
                            };
                            assert_eq!(bit(&written, index), expected);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_start_far_past_the_table_is_refused() {
        let mut bytes = [0];
        let mut view = BitsMut::new(&mut bytes, 1);
        assert_eq!(
            view.copy_from_table(Bits::new(&[1], 8), u16::MAX),
            ADDRESS_ERROR
        );
        assert_eq!(
            Bits::single(true).copy_to_table(&mut view, u16::MAX),
            ADDRESS_ERROR
        );
        assert_eq!(bytes, [0]);
    }
}
