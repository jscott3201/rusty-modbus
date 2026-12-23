//! Grouping the things to read into few requests.

use core::cmp::Reverse;
use core::fmt::Debug;
use core::iter;

use rusty_modbus_types::{Address, DataTable, MAX_READ_COILS, MAX_READ_REGISTERS};

use crate::error::GroupError;
use crate::point::{Point, is_bit_table};

/// One or more registers, or bits, that follow each other in one table.
///
/// [`Point::span`] and [`Point::scale_register_span`] give the spans of a point.
/// [`Span::new`] is for anything else that has to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    table: DataTable,
    address: Address,
    // At least 1, and the last address is at most 65535.
    count: u16,
}

impl Span {
    /// `count` registers or bits from a zero-based address. `None` if `count` is 0 or
    /// they run past address 65535.
    #[must_use]
    pub fn new(table: DataTable, address: Address, count: u16) -> Option<Self> {
        address.0.checked_add(count.checked_sub(1)?)?;
        Some(Self {
            table,
            address,
            count,
        })
    }

    /// The table that holds it.
    #[must_use]
    pub const fn table(self) -> DataTable {
        self.table
    }

    /// The first address, zero-based as sent in the request.
    #[must_use]
    pub const fn address(self) -> Address {
        self.address
    }

    /// The number of registers or bits, at least 1.
    #[must_use]
    pub const fn count(self) -> u16 {
        self.count
    }

    /// The part of an answer that belongs to `wanted`, ready for [`Point::decode`], or
    /// the one bit for [`Point::decode_bit`].
    ///
    /// `answer` is what a read of this whole span gave: a `u16` for each register, or a
    /// `bool` for each bit. `None` if it has another length, or if this span does not
    /// hold all of `wanted`.
    #[must_use]
    pub fn part<V>(self, answer: &[V], wanted: Self) -> Option<&[V]> {
        if answer.len() != usize::from(self.count) || wanted.table != self.table {
            return None;
        }
        let start = wanted.address.0.checked_sub(self.address.0)?;
        answer.get(start.into()..)?.get(..wanted.count.into())
    }

    fn last(self) -> u16 {
        self.address.0 + (self.count - 1)
    }

    /// One span over both, if the limits allow a request for it. `next` must not start
    /// before `self`.
    fn join(self, next: Self, limits: ReadLimits) -> Option<Self> {
        // `next` may end inside `self`.
        let last = self.last().max(next.last());
        let unwanted = next.address.0.saturating_sub(self.last()).saturating_sub(1);
        // One less than the count, which could be 65536.
        let after_first = last - self.address.0;

        let allowed = next.table == self.table
            && unwanted <= limits.max_gap
            && after_first < limits.max_count(self.table);
        allowed.then(|| Self {
            count: after_first + 1,
            ..self
        })
    }
}

impl Point {
    /// What to read for the point itself.
    #[must_use]
    pub fn span(&self) -> Span {
        Span {
            table: self.fields().table,
            address: self.fields().address,
            count: self.count(),
        }
    }

    /// What to read for its scale register, which may be far away or in another table.
    /// `None` when the point has none.
    #[must_use]
    pub fn scale_register_span(&self) -> Option<Span> {
        self.scale_register().map(|register| Span {
            table: register.table,
            address: register.address,
            count: self.scale_register_count(),
        })
    }
}

/// What [`group_reads`] may ask of a device in one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadLimits {
    /// The most registers in one request, 1 to 125. 125 unless set.
    pub max_registers: u16,
    /// The most coils or discrete inputs in one request, 1 to 2000. 2000 unless set.
    pub max_bits: u16,
    /// The most unwanted registers or bits to read between two things in order to join
    /// them. 0 joins only things that touch or overlap.
    pub max_gap: u16,
}

impl ReadLimits {
    /// Requests as long as the protocol allows.
    ///
    /// `max_gap` has no default, because some devices refuse a whole request that
    /// touches an address they do not have.
    #[must_use]
    pub const fn new(max_gap: u16) -> Self {
        Self {
            max_registers: MAX_READ_REGISTERS,
            max_bits: MAX_READ_COILS,
            max_gap,
        }
    }

    fn max_count(self, table: DataTable) -> u16 {
        if is_bit_table(table) {
            self.max_bits
        } else {
            self.max_registers
        }
    }
}

/// One request, from [`group_reads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadRequest<'a, T> {
    /// What to ask the device for. [`Span::part`] cuts its answer up again.
    pub span: Span,
    /// The things that the request covers, each of them whole.
    pub covered: &'a [(Span, T)],
}

/// Groups things to read into as few requests as the limits allow.
///
/// All things must be in one device. A [`Span`] does not say which device it is in, so
/// group each unit id on its own.
///
/// The things can be in any order and any table, and may repeat or overlap. Beside each
/// span is anything that the caller wants back with it, such as an index. The slice is
/// sorted in place, and each request borrows its part of it.
///
/// Every thing is covered whole by exactly one request. The requests for one table come
/// together, in order of address. An address is read twice only if two things overlap
/// in part and end up in different requests. A value and its scale register may also end
/// up in different requests, even as neighbours; a [`Span`] over both keeps them in one.
///
/// ```
/// use rusty_modbus_registers::{ReadLimits, group_reads};
/// # use rusty_modbus_registers::{
/// #     ByteOrder, DataType, Point, PointFields, Reading, Scale, ScaleKind, ScaleRegister,
/// #     Value, WordOrder,
/// # };
/// # use rusty_modbus_types::{Address, DataTable};
/// #
/// # let point = |address, scale| {
/// #     let mut fields =
/// #         PointFields::new(DataTable::HoldingRegister, Address(address), DataType::U16);
/// #     fields.word_order = Some(WordOrder::HighWordFirst);
/// #     fields.byte_order = Some(ByteOrder::HighByteFirst);
/// #     fields.scale = Some(scale);
/// #     Point::new(fields)
/// # };
/// # let mut tenths = Scale::new();
/// # tenths.factor = 0.1;
/// # let voltage = point(40, tenths)?;
/// # let mut from_register = Scale::new();
/// # from_register.from_register = Some(ScaleRegister::new(
/// #     ScaleKind::PowerOfTen,
/// #     DataTable::InputRegister,
/// #     Address(7),
/// #     DataType::I16,
/// #     WordOrder::HighWordFirst,
/// #     ByteOrder::HighByteFirst,
/// # ));
/// # let power = point(44, from_register)?;
/// # let mut holding_registers = [0; 100];
/// # holding_registers[40] = 2300;
/// # holding_registers[44] = 15;
/// # let mut input_registers = [0; 100];
/// # input_registers[7] = 2;
/// # let mut readings = Vec::new();
///
/// // `power` is scaled by an input register, which has to be read too.
/// let points = [voltage, power];
/// let mut wanted: Vec<_> = points
///     .iter()
///     .flat_map(|point| [Some(point.span()), point.scale_register_span()])
///     .flatten()
///     .map(|span| (span, ())) // or an index, which `request.covered` gives back
///     .collect();
///
/// // Read up to 8 unwanted registers to join two points, and at most 100 at once.
/// let mut limits = ReadLimits::new(8);
/// limits.max_registers = 100;
///
/// let mut answers = Vec::new();
/// for request in group_reads(&mut wanted, limits)? {
///     // A client would send the request here. This device is two arrays.
///     let device = match request.span.table() {
///         DataTable::HoldingRegister => &holding_registers,
///         _ => &input_registers,
///     };
///     let start = usize::from(request.span.address().0);
///     let answer = &device[start..][..request.span.count().into()];
///     answers.push((request.span, answer));
/// }
/// assert_eq!(answers.len(), 2); // holding registers 40 to 44, and input register 7
///
/// // If no answer holds a span, `decode` refuses the empty slice.
/// let find = |span| {
///     let part = answers.iter().find_map(|(read, answer)| read.part(answer, span));
///     part.unwrap_or(&[])
/// };
/// for point in &points {
///     let scale_register = point.scale_register_span().map_or(&[][..], find);
///     let reading = point.decode(find(point.span()), scale_register, &mut [])?;
///     println!("{reading:?}"); // 230.0, then 1500.0
/// #   readings.push(reading);
/// }
/// # let good = |value| Reading::Good(Value::Float(value));
/// # assert_eq!(readings, [good(230.0), good(1500.0)]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error if a limit is 0 or above what the protocol allows, or if one thing
/// is longer than the largest request, since a value is never split. The slice is then
/// unchanged.
pub fn group_reads<T>(
    wanted: &mut [(Span, T)],
    limits: ReadLimits,
) -> Result<impl Iterator<Item = ReadRequest<'_, T>> + Clone + Debug, GroupError> {
    if !(1..=MAX_READ_REGISTERS).contains(&limits.max_registers) {
        return Err(GroupError::OutOfRange("max_registers"));
    }
    if !(1..=MAX_READ_COILS).contains(&limits.max_bits) {
        return Err(GroupError::OutOfRange("max_bits"));
    }
    for &(span, _) in &*wanted {
        let maximum = limits.max_count(span.table);
        if span.count > maximum {
            return Err(GroupError::TooLong { span, maximum });
        }
    }

    // With the longest first, all that starts at one address goes into one request.
    wanted.sort_unstable_by_key(|(span, _)| (span.table as u8, span.address, Reverse(span.count)));

    let mut rest: &[_] = wanted;
    Ok(iter::from_fn(move || {
        let mut span = rest.first()?.0;
        let mut covered = 1;
        while let Some(&(next, _)) = rest.get(covered)
            && let Some(joined) = span.join(next, limits)
        {
            span = joined;
            covered += 1;
        }
        let (covered, others) = rest.split_at(covered);
        rest = others;
        Some(ReadRequest { span, covered })
    }))
}
