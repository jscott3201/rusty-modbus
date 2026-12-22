//! The order of registers, and of the bytes inside them.

use crate::point::{ByteOrder, WordOrder};

/// One rule for every type: with the most significant byte or the first character
/// first, `LowWordFirst` reverses the registers and `LowByteFirst` swaps the bytes
/// inside each.
#[derive(Clone, Copy)]
pub(crate) struct Order {
    pub(crate) word: WordOrder,
    pub(crate) byte: ByteOrder,
}

impl Order {
    /// Fills `bytes`, most significant first, two from each register.
    pub(crate) fn read(self, registers: &[u16], bytes: &mut [u8]) {
        let split: fn(u16) -> [u8; 2] = match self.byte {
            ByteOrder::HighByteFirst => u16::to_be_bytes,
            ByteOrder::LowByteFirst => u16::to_le_bytes,
        };
        let copy = |(pair, register): (&mut [u8; 2], &u16)| *pair = split(*register);
        let pairs = bytes.as_chunks_mut().0.iter_mut();
        match self.word {
            WordOrder::HighWordFirst => pairs.zip(registers).for_each(copy),
            WordOrder::LowWordFirst => pairs.zip(registers.iter().rev()).for_each(copy),
        }
    }

    pub(crate) fn read_array<const N: usize>(self, registers: &[u16]) -> [u8; N] {
        let mut bytes = [0; N];
        self.read(registers, &mut bytes);
        bytes
    }

    /// Fills `registers` from bytes, most significant first, and then with zeros.
    pub(crate) fn write(self, bytes: impl IntoIterator<Item = u8>, registers: &mut [u16]) {
        let join: fn([u8; 2]) -> u16 = match self.byte {
            ByteOrder::HighByteFirst => u16::from_be_bytes,
            ByteOrder::LowByteFirst => u16::from_le_bytes,
        };
        let mut bytes = bytes.into_iter();
        let mut next = || bytes.next().unwrap_or(0);
        let fill = |register: &mut u16| *register = join([next(), next()]);
        match self.word {
            WordOrder::HighWordFirst => registers.iter_mut().for_each(fill),
            WordOrder::LowWordFirst => registers.iter_mut().rev().for_each(fill),
        }
    }
}
