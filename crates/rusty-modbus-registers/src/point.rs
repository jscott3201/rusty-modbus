//! What a point is, and the rules that its description must keep.

use core::cmp::Ordering;
use core::ops::RangeInclusive;

use rusty_modbus_types::{Address, DataTable};

use crate::error::PointError;
use crate::number::Number;
use crate::order::Order;

/// The type of a raw number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
#[non_exhaustive]
pub enum DataType {
    /// One bit: a coil, a discrete input, or the bit of a register that `mask` picks.
    Bit,
    /// Unsigned, one register.
    U16,
    /// Signed, one register.
    I16,
    /// Unsigned, two registers.
    U32,
    /// Signed, two registers.
    I32,
    /// Unsigned, four registers.
    U64,
    /// Signed, four registers.
    I64,
    /// IEEE 754 single precision, two registers.
    F32,
    /// IEEE 754 double precision, four registers.
    F64,
    /// UTF-8 text, two bytes in each register.
    Text,
}

impl DataType {
    /// The integers that the raw number can be. `None` for floats and text.
    pub(crate) fn integers(self) -> Option<RangeInclusive<i128>> {
        match self {
            // The raw number of a bit is its whole register.
            Self::Bit | Self::U16 => Some(u16::MIN.into()..=u16::MAX.into()),
            Self::I16 => Some(i16::MIN.into()..=i16::MAX.into()),
            Self::U32 => Some(u32::MIN.into()..=u32::MAX.into()),
            Self::I32 => Some(i32::MIN.into()..=i32::MAX.into()),
            Self::U64 => Some(u64::MIN.into()..=u64::MAX.into()),
            Self::I64 => Some(i64::MIN.into()..=i64::MAX.into()),
            Self::F32 | Self::F64 | Self::Text => None,
        }
    }

    /// Whether `raw` is a number of this type.
    pub(crate) fn holds(self, raw: Number) -> bool {
        match (self.integers(), raw) {
            (Some(integers), Number::Integer(raw)) => integers.contains(&raw),
            (Some(_), Number::Float(_)) => false,
            (None, raw) if self == Self::F32 => raw.to_f32().is_finite(),
            (None, raw) => raw.to_f64().is_finite(),
        }
    }

    /// Registers that one value takes, except for text, which states its own length.
    fn count(self) -> u16 {
        match self {
            Self::Bit | Self::U16 | Self::I16 => 1,
            Self::U32 | Self::I32 | Self::F32 => 2,
            Self::U64 | Self::I64 | Self::F64 => 4,
            Self::Text => 0,
        }
    }
}

/// Which register of a value comes first.
///
/// There is no default, because a wrong order still gives a believable number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
#[non_exhaustive]
pub enum WordOrder {
    /// The register with the most significant bytes, or the first characters.
    HighWordFirst,
    /// The register with the least significant bytes, or the last characters.
    LowWordFirst,
}

/// Which byte of each register comes first.
///
/// There is no default, because a wrong order still gives a believable number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ByteOrder {
    /// The more significant byte, or the first character. Modbus itself uses this.
    HighByteFirst,
    /// The less significant byte, or the second character.
    LowByteFirst,
}

/// What the number in a scale register means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ScaleKind {
    /// Multiply by ten to that power, which is an integer from -10 to 10.
    PowerOfTen,
    /// Multiply by that number.
    Multiplier,
}

/// A second register to scale by: `from_register` in a [`Scale`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct ScaleRegister {
    /// What its number means.
    pub kind: ScaleKind,
    /// An input register or a holding register.
    pub table: DataTable,
    /// Zero-based, as sent in the request.
    pub address: Address,
    /// A number, and for [`ScaleKind::PowerOfTen`] an integer.
    pub data_type: DataType,
    /// Which register comes first.
    pub word_order: WordOrder,
    /// Which byte of each register comes first.
    pub byte_order: ByteOrder,
    /// The raw number that the device sends when it has no value.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub not_available: Option<Number>,
}

/// How a raw number becomes a value: `raw * factor * from_register + offset`.
///
/// The default changes nothing except that the value becomes a float.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct Scale {
    /// 1 unless given. Not 0.
    pub factor: f64,
    /// 0 unless given.
    pub offset: f64,
    /// A second register to multiply by.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub from_register: Option<ScaleRegister>,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            factor: 1.0,
            offset: 0.0,
            from_register: None,
        }
    }
}

/// The believable values. Both bounds are included.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct Plausible {
    /// The lowest believable value.
    pub low: Number,
    /// The highest believable value.
    pub high: Number,
}

/// The fields of a point, not yet checked. [`Point::new`] checks them.
///
/// With struct update syntax over [`PointFields::new`], code states only the fields
/// that apply, and still builds when a later release adds a field.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct PointFields {
    /// The table that holds the point.
    pub table: DataTable,
    /// Zero-based, as sent in the request.
    pub address: Address,
    /// The type of the raw number.
    pub data_type: DataType,
    /// Registers held by a text, and required there.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub length: Option<u16>,
    /// Which register comes first. Required in a register table.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub word_order: Option<WordOrder>,
    /// Which byte of each register comes first. Required in a register table.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub byte_order: Option<ByteOrder>,
    /// The bits of the raw number that belong to this point: one run of adjacent
    /// bits. Required for a `bit` in a register table.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub mask: Option<u64>,
    /// How the raw number becomes a value.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub scale: Option<Scale>,
    /// The believable values.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub plausible: Option<Plausible>,
    /// The raw number that the device sends when it has no value.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub not_available: Option<Number>,
}

impl PointFields {
    /// The three fields that every point has, and none of the others.
    #[must_use]
    pub const fn new(table: DataTable, address: Address, data_type: DataType) -> Self {
        Self {
            table,
            address,
            data_type,
            length: None,
            word_order: None,
            byte_order: None,
            mask: None,
            scale: None,
            plausible: None,
            not_available: None,
        }
    }
}

/// A point whose description keeps every rule of ADR 0011.
///
/// With the `serde` feature it is saved as its [`PointFields`], and loading checks
/// them as [`Point::new`] does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point(PointFields);

impl Point {
    /// Checks a description.
    ///
    /// # Errors
    ///
    /// Returns the first rule that the description breaks.
    pub fn new(fields: PointFields) -> Result<Self, PointError> {
        check_fields_apply(&fields)?;

        let point = Self(fields);
        if point.count() == 0 {
            return Err(PointError::OutOfRange("length"));
        }
        check_address(fields.address, point.count(), "address")?;
        if let Some(mask) = fields.mask {
            check_mask(mask, fields.data_type)?;
        }
        if let Some(scale) = fields.scale {
            check_scale(&scale)?;
        }
        if let Some(Plausible { low, high }) = fields.plausible {
            check_number(low, "plausible.low")?;
            check_number(high, "plausible.high")?;
            if low.compare(high) == Some(Ordering::Greater) {
                return Err(PointError::LowAboveHigh);
            }
        }
        check_not_available(fields.not_available, fields.data_type, "not_available")?;
        Ok(point)
    }

    /// The checked description.
    #[must_use]
    pub const fn fields(&self) -> &PointFields {
        &self.0
    }

    /// Registers that the point occupies from its address, or 1 for a bit in a bit
    /// table.
    #[must_use]
    pub fn count(&self) -> u16 {
        self.0.length.unwrap_or_else(|| self.0.data_type.count())
    }

    /// Registers that the scale register occupies from its own address, or 0 when
    /// the point has none.
    #[must_use]
    pub fn scale_register_count(&self) -> u16 {
        self.scale_register()
            .map_or(0, |register| register.data_type.count())
    }

    pub(crate) fn scale_register(&self) -> Option<&ScaleRegister> {
        self.0.scale.as_ref()?.from_register.as_ref()
    }

    /// The order of the registers. `None` in a bit table.
    pub(crate) fn order(&self) -> Option<Order> {
        Some(Order {
            word: self.0.word_order?,
            byte: self.0.byte_order?,
        })
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Point {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Point {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(PointFields::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Whether a kind of point has a field.
#[derive(Clone, Copy)]
enum Applies {
    No,
    Optional,
    Required,
}

/// The table of fields that apply in ADR 0011.
fn check_fields_apply(fields: &PointFields) -> Result<(), PointError> {
    use Applies::{No, Optional, Required};
    use DataType::{Bit, F32, F64, I16, I32, I64, Text, U16, U32, U64};

    let [orders, length, mask, scale_and_plausible, not_available] =
        match (is_bit_table(fields.table), fields.data_type) {
            (true, Bit) => [No, No, No, No, No],
            (true, _) => return Err(PointError::DataType("data_type")),
            (false, Bit) => [Required, No, Required, No, Optional],
            (false, U16 | U32 | U64) => [Required, No, Optional, Optional, Optional],
            (false, I16 | I32 | I64 | F32 | F64) => [Required, No, No, Optional, Optional],
            (false, Text) => [Required, Required, No, No, No],
        };
    for (applies, given, name) in [
        (length, fields.length.is_some(), "length"),
        (orders, fields.word_order.is_some(), "word_order"),
        (orders, fields.byte_order.is_some(), "byte_order"),
        (mask, fields.mask.is_some(), "mask"),
        (scale_and_plausible, fields.scale.is_some(), "scale"),
        (scale_and_plausible, fields.plausible.is_some(), "plausible"),
        (
            not_available,
            fields.not_available.is_some(),
            "not_available",
        ),
    ] {
        match (applies, given) {
            (No, true) => return Err(PointError::DoesNotApply(name)),
            (Required, false) => return Err(PointError::Missing(name)),
            _ => {}
        }
    }
    Ok(())
}

fn is_bit_table(table: DataTable) -> bool {
    matches!(table, DataTable::Coil | DataTable::DiscreteInput)
}

fn check_address(address: Address, count: u16, name: &'static str) -> Result<(), PointError> {
    match address.0.checked_add(count - 1) {
        Some(_) => Ok(()),
        None => Err(PointError::PastLastAddress(name)),
    }
}

fn check_mask(mask: u64, data_type: DataType) -> Result<(), PointError> {
    // Only one run of ones leaves nothing but the zeros on either side of it.
    let one_run = mask.leading_zeros() + mask.count_ones() + mask.trailing_zeros() == u64::BITS;
    let fits = data_type.holds(Number::Integer(mask.into()));
    let one_bit = data_type != DataType::Bit || mask.is_power_of_two();
    if one_run && fits && one_bit {
        Ok(())
    } else {
        Err(PointError::Mask)
    }
}

fn check_scale(scale: &Scale) -> Result<(), PointError> {
    check_number(Number::Float(scale.factor), "scale.factor")?;
    if scale.factor == 0.0 {
        return Err(PointError::ZeroFactor);
    }
    check_number(Number::Float(scale.offset), "scale.offset")?;

    let Some(register) = scale.from_register else {
        return Ok(());
    };
    let possible = !is_bit_table(register.table)
        && match (register.kind, register.data_type) {
            (_, DataType::Bit | DataType::Text) => false,
            (ScaleKind::PowerOfTen, data_type) => data_type.integers().is_some(),
            (ScaleKind::Multiplier, _) => true,
        };
    if !possible {
        return Err(PointError::DataType("scale.from_register.data_type"));
    }
    check_address(
        register.address,
        register.data_type.count(),
        "scale.from_register.address",
    )?;
    check_not_available(
        register.not_available,
        register.data_type,
        "scale.from_register.not_available",
    )
}

fn check_not_available(
    number: Option<Number>,
    data_type: DataType,
    name: &'static str,
) -> Result<(), PointError> {
    let Some(number) = number else {
        return Ok(());
    };
    check_number(number, name)?;
    if data_type.holds(number) {
        Ok(())
    } else {
        Err(PointError::OutOfRange(name))
    }
}

/// A float must be finite, and an integer must fit in 64 bits so that it can be saved.
fn check_number(number: Number, name: &'static str) -> Result<(), PointError> {
    match number {
        Number::Float(float) if !float.is_finite() => Err(PointError::NotFinite(name)),
        Number::Integer(integer)
            if !(i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&integer) =>
        {
            Err(PointError::OutOfRange(name))
        }
        _ => Ok(()),
    }
}
