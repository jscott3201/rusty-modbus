//! From registers to a value, and back.

use core::cmp::Ordering;

use crate::error::{DecodeError, EncodeError};
use crate::number::{Number, round};
use crate::order::Order;
use crate::point::{DataType, Plausible, Point, ScaleKind};

/// The value of a point. Exhaustive on purpose, so that a caller handles every kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    /// The value of a `bit`.
    Bit(bool),
    /// The exact value of an integer type without `scale`.
    Integer(i128),
    /// The value of a float, or of any number with `scale`.
    Float(f64),
    /// The value of a `text`.
    Text(&'a str),
}

impl Value<'_> {
    fn from_number(number: Number) -> Self {
        match number {
            Number::Integer(integer) => Self::Integer(integer),
            Number::Float(float) => Self::Float(float),
        }
    }
}

/// What a read of a point gives. Exhaustive on purpose, so that a caller handles every
/// case.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading<'a> {
    /// A good value.
    Good(Value<'a>),
    /// A value that is infinite, or outside `plausible`.
    Implausible(Value<'a>),
    /// The device has no value, or sent something that is not one.
    NotAvailable,
}

/// What a scale register multiplies by. Dividing by an exact power of ten is closer
/// than multiplying by a rounded negative one.
#[derive(Clone, Copy)]
struct Multiplier {
    multiply: f64,
    divide: f64,
}

/// `powi` is not in `core`. All of these are exact.
const POWERS_OF_TEN: [f64; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

impl Point {
    /// Decodes a point in a register table.
    ///
    /// `scale_register` is the contents of the register in `from_register`, and empty
    /// for a point without one. `text` is memory for the characters of a `text`, two
    /// bytes for each register, and is not used for other types.
    ///
    /// # Errors
    ///
    /// Returns an error if the point is in a bit table, a slice is not as long as
    /// [`count`](Self::count) or [`scale_register_count`](Self::scale_register_count)
    /// says, or `text` is too small.
    pub fn decode<'t>(
        &self,
        registers: &[u16],
        scale_register: &[u16],
        text: &'t mut [u8],
    ) -> Result<Reading<'t>, DecodeError> {
        let order = self.order().ok_or(DecodeError::WrongTable)?;
        let expected = usize::from(self.count());
        if registers.len() != expected {
            return Err(DecodeError::RegisterCount {
                expected,
                actual: registers.len(),
            });
        }
        let expected = usize::from(self.scale_register_count());
        if scale_register.len() != expected {
            return Err(DecodeError::ScaleRegisterCount {
                expected,
                actual: scale_register.len(),
            });
        }

        if let Some(raw) = read_raw(self.fields().data_type, order, registers) {
            return Ok(self.interpret(raw, self.multiplier(scale_register)));
        }
        let required = registers.len() * 2;
        let available = text.len();
        let bytes = text
            .get_mut(..required)
            .ok_or(DecodeError::TextBufferTooSmall {
                required,
                available,
            })?;
        order.read(registers, bytes);
        Ok(read_text(bytes))
    }

    /// Decodes a point in a bit table.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::WrongTable`] if the point is in a register table.
    pub fn decode_bit(&self, bit: bool) -> Result<Reading<'static>, DecodeError> {
        match self.order() {
            None => Ok(Reading::Good(Value::Bit(bit))),
            Some(_) => Err(DecodeError::WrongTable),
        }
    }

    /// Encodes a value for a point in a register table.
    ///
    /// `scale_register` is the contents of the register in `from_register`, and empty
    /// for a point without one. `registers` is changed only on success.
    ///
    /// The table is not checked for being writable, because a device encodes its input
    /// registers too.
    ///
    /// # Errors
    ///
    /// Returns an error if the point is in a bit table, a slice is not as long as
    /// [`count`](Self::count) or [`scale_register_count`](Self::scale_register_count)
    /// says, or ADR 0011 refuses the write.
    pub fn encode(
        &self,
        value: Value<'_>,
        scale_register: &[u16],
        registers: &mut [u16],
    ) -> Result<(), EncodeError> {
        let order = self.order().ok_or(EncodeError::WrongTable)?;
        let expected = usize::from(self.count());
        if registers.len() != expected {
            return Err(EncodeError::RegisterCount {
                expected,
                actual: registers.len(),
            });
        }
        let expected = usize::from(self.scale_register_count());
        if scale_register.len() != expected {
            return Err(EncodeError::ScaleRegisterCount {
                expected,
                actual: scale_register.len(),
            });
        }

        if self.fields().mask.is_some() {
            return Err(EncodeError::Masked);
        }
        let number = match (self.fields().data_type, value) {
            (DataType::Text, Value::Text(text)) => {
                let maximum = registers.len() * 2;
                if text.len() > maximum {
                    return Err(EncodeError::TextTooLong {
                        maximum,
                        length: text.len(),
                    });
                }
                if text.contains('\0') || text.ends_with(' ') {
                    return Err(EncodeError::TextReadsBackDifferently);
                }
                order.write(text.bytes(), registers);
                return Ok(());
            }
            (DataType::Text, _) | (_, Value::Bit(_) | Value::Text(_)) => {
                return Err(EncodeError::WrongKind);
            }
            (_, Value::Integer(integer)) => Number::Integer(integer),
            (_, Value::Float(float)) => Number::Float(float),
        };
        match self.raw_for(number, scale_register)? {
            Number::Float(raw) if self.fields().data_type == DataType::F32 => {
                order.write(Number::Float(raw).to_f32().to_be_bytes(), registers);
            }
            Number::Float(raw) => order.write(raw.to_be_bytes(), registers),
            Number::Integer(raw) => {
                let bytes = raw.to_be_bytes();
                let unused = bytes.len() - registers.len() * 2;
                order.write(bytes.into_iter().skip(unused), registers);
            }
        }
        Ok(())
    }

    /// Encodes a value for a point in a bit table.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::WrongTable`] if the point is in a register table, and
    /// [`EncodeError::WrongKind`] if the value is not a bit.
    pub fn encode_bit(&self, value: Value<'_>) -> Result<bool, EncodeError> {
        match (self.order(), value) {
            (Some(_), _) => Err(EncodeError::WrongTable),
            (None, Value::Bit(bit)) => Ok(bit),
            (None, _) => Err(EncodeError::WrongKind),
        }
    }

    /// Steps 2 to 5 of ADR 0011. `multiplier` is `None` when the scale register has
    /// no value.
    fn interpret(&self, raw: Number, multiplier: Option<Multiplier>) -> Reading<'static> {
        let fields = self.fields();
        if equals(raw, fields.not_available, fields.data_type) {
            return Reading::NotAvailable;
        }
        let Some(Multiplier { multiply, divide }) = multiplier else {
            return Reading::NotAvailable;
        };
        let raw = match (raw, fields.mask) {
            (Number::Integer(raw), Some(mask)) => {
                Number::Integer((raw & i128::from(mask)) >> mask.trailing_zeros())
            }
            (raw, _) => raw,
        };
        if fields.data_type == DataType::Bit {
            return Reading::Good(Value::Bit(raw != Number::Integer(0)));
        }
        let value = match fields.scale {
            Some(scale) => {
                Number::Float(raw.to_f64() * scale.factor * multiply / divide + scale.offset)
            }
            None => raw,
        };
        match value {
            Number::Float(value) if value.is_nan() => Reading::NotAvailable,
            value if self.is_plausible(value) => Reading::Good(Value::from_number(value)),
            value => Reading::Implausible(Value::from_number(value)),
        }
    }

    /// Whether a value is finite and inside `plausible`.
    fn is_plausible(&self, value: Number) -> bool {
        if matches!(value, Number::Float(value) if !value.is_finite()) {
            return false;
        }
        let Some(Plausible { low, high }) = self.fields().plausible else {
            return true;
        };
        match value {
            Number::Integer(_) => {
                low.compare(value) != Some(Ordering::Greater)
                    && value.compare(high) != Some(Ordering::Greater)
            }
            Number::Float(value) => {
                let offset = self.fields().scale.map_or(0.0, |scale| scale.offset);
                let margin = |bound: f64| bound.abs().max(offset.abs()) / 1e6;
                let (low, high) = (low.to_f64(), high.to_f64());
                value >= low - margin(low) && value <= high + margin(high)
            }
        }
    }

    /// The raw number for a value, or the reason to refuse it.
    fn raw_for(&self, value: Number, scale_register: &[u16]) -> Result<Number, EncodeError> {
        let fields = self.fields();
        let multiplier = self.multiplier(scale_register);
        let is_integer = fields.data_type.integers().is_some();

        let raw = if is_integer && fields.scale.is_none() {
            if matches!(value, Number::Float(_)) {
                return Err(EncodeError::WrongKind);
            }
            if !self.is_plausible(value) {
                return Err(EncodeError::Implausible);
            }
            value
        } else {
            let value = value.to_f64();
            if !value.is_finite() {
                return Err(EncodeError::NotFinite);
            }
            if !self.is_plausible(Number::Float(value)) {
                return Err(EncodeError::Implausible);
            }
            let Multiplier { multiply, divide } =
                multiplier.ok_or(EncodeError::ScaleNotAvailable)?;
            let scale = fields.scale.unwrap_or_default();
            let raw = (value - scale.offset) * divide / multiply / scale.factor;
            if is_integer {
                Number::Integer(round(raw))
            } else {
                Number::Float(raw)
            }
        };

        if !fields.data_type.holds(raw) {
            return Err(EncodeError::OutOfRange);
        }
        // From here on, the number that the registers will hold.
        let raw = match raw {
            Number::Float(_) if fields.data_type == DataType::F32 => {
                Number::Float(raw.to_f32().into())
            }
            raw => raw,
        };
        if equals(raw, fields.not_available, fields.data_type) {
            return Err(EncodeError::EqualsNotAvailable);
        }
        match self.interpret(raw, multiplier) {
            Reading::Good(_) => Ok(raw),
            Reading::Implausible(_) | Reading::NotAvailable => {
                Err(EncodeError::ReadsBackImplausible)
            }
        }
    }

    /// What the scale register multiplies by: 1 for a point without one, and `None`
    /// when it has no value.
    fn multiplier(&self, scale_register: &[u16]) -> Option<Multiplier> {
        let mut multiplier = Multiplier {
            multiply: 1.0,
            divide: 1.0,
        };
        let Some(register) = self.scale_register() else {
            return Some(multiplier);
        };
        let order = Order {
            word: register.word_order,
            byte: register.byte_order,
        };
        let raw = read_raw(register.data_type, order, scale_register)?;
        if equals(raw, register.not_available, register.data_type) {
            return None;
        }
        match (register.kind, raw) {
            (ScaleKind::Multiplier, raw) => {
                let number = raw.to_f64();
                // A 0 would make every value the offset.
                if number == 0.0 || !number.is_finite() {
                    return None;
                }
                multiplier.multiply = number;
            }
            (ScaleKind::PowerOfTen, Number::Integer(power)) => {
                let index = usize::try_from(power.unsigned_abs()).ok()?;
                let ten = *POWERS_OF_TEN.get(index)?;
                if power < 0 {
                    multiplier.divide = ten;
                } else {
                    multiplier.multiply = ten;
                }
            }
            // `Point::new` refuses a power of a float type.
            (ScaleKind::PowerOfTen, Number::Float(_)) => return None,
        }
        Some(multiplier)
    }
}

/// Step 1 of ADR 0011. `None` for text, which is not a number.
fn read_raw(data_type: DataType, order: Order, registers: &[u16]) -> Option<Number> {
    Some(match data_type {
        DataType::Bit | DataType::U16 => {
            Number::Integer(u16::from_be_bytes(order.read_array(registers)).into())
        }
        DataType::I16 => Number::Integer(i16::from_be_bytes(order.read_array(registers)).into()),
        DataType::U32 => Number::Integer(u32::from_be_bytes(order.read_array(registers)).into()),
        DataType::I32 => Number::Integer(i32::from_be_bytes(order.read_array(registers)).into()),
        DataType::U64 => Number::Integer(u64::from_be_bytes(order.read_array(registers)).into()),
        DataType::I64 => Number::Integer(i64::from_be_bytes(order.read_array(registers)).into()),
        DataType::F32 => Number::Float(f32::from_be_bytes(order.read_array(registers)).into()),
        DataType::F64 => Number::Float(f64::from_be_bytes(order.read_array(registers))),
        DataType::Text => return None,
    })
}

/// Whether a raw number is the one that means not available, as numbers of the
/// point's own type.
#[expect(
    clippy::float_cmp,
    reason = "a device sends exactly this number, and nothing was calculated"
)]
fn equals(raw: Number, not_available: Option<Number>, data_type: DataType) -> bool {
    match (raw, not_available) {
        (_, None) => false,
        (Number::Integer(_), Some(number)) => raw == number,
        (Number::Float(_), Some(number)) if data_type == DataType::F32 => {
            raw.to_f32() == number.to_f32()
        }
        (Number::Float(raw), Some(number)) => raw == number.to_f64(),
    }
}

fn read_text(bytes: &[u8]) -> Reading<'_> {
    let text = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    match core::str::from_utf8(text) {
        Ok(text) => Reading::Good(Value::Text(text.trim_end_matches(' '))),
        Err(_) => Reading::NotAvailable,
    }
}
