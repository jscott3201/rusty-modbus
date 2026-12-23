//! How a unit misbehaves, for which requests, and when.

use std::time::Duration;

use rusty_modbus_codec::{RequestPdu, decode_request};
use rusty_modbus_types::{
    Address, ExceptionCode, FunctionCode, MAX_READ_COILS, MAX_READ_DISCRETE_INPUTS,
    MAX_READ_REGISTERS, MAX_RW_READ_REGISTERS, MAX_WRITE_COILS, MAX_WRITE_REGISTERS, Quantity,
};
use serde::{Deserialize, Serialize};

use crate::error::ConfigProblem;
use crate::object::Object;

/// One way in which a unit misbehaves.
///
/// The configuration has these, and a test adds and removes them while the simulator runs.
/// Without a [`trigger`](Self::trigger) a fault applies to every request to its unit, and
/// without a [`start`](Self::start) and an [`end`](Self::end) all the time. The end itself no
/// longer belongs to it. A request counts for the time at which the unit starts on it.
///
/// Faults can apply together, such as a delay and an exception, but two that contradict
/// each other are refused.
///
/// ```
/// use std::time::Duration;
///
/// use rusty_modbus_sim::Fault;
/// use rusty_modbus_types::{ExceptionCode, FunctionCode};
///
/// // Refuses to read holding register 40, from the fifth to the tenth second.
/// let fault = Fault::exception(ExceptionCode::IllegalDataAddress)
///     .on_function(FunctionCode::ReadHoldingRegisters)
///     .on_address(40)
///     .starting_at(Duration::from_secs(5))
///     .ending_at(Duration::from_secs(10));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FaultForm", into = "FaultForm")]
pub struct Fault {
    /// What the unit does.
    pub kind: FaultKind,
    /// The requests that it applies to.
    pub trigger: Trigger,
    /// When it begins, counted from the start of the simulator.
    pub start: Duration,
    /// When it is over, counted from the start of the simulator.
    pub end: Option<Duration>,
    /// A text for people. The simulator ignores it.
    pub note: Option<String>,
}

/// What a unit does when it misbehaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FaultKind {
    /// Drops requests when they arrive. They are not answered later either.
    Silence,
    /// Runs a request, and then holds its answer back.
    ///
    /// The server runs the requests of one connection one after the other. So the requests
    /// behind this one wait too, also those to other units. Other connections go on, even
    /// with requests to this unit.
    Delay {
        /// The shortest delay.
        min: Duration,
        /// The longest delay. If it is the shortest one too, each request gets the same.
        max: Duration,
        /// The start of the series of random delays, which are whole milliseconds between the
        /// two. The same seed gives the same ones, in the order in which the unit gets the
        /// requests.
        seed: u64,
    },
    /// Answers with this exception. The request does not run.
    Exception(ExceptionCode),
    /// Has the words of all [values](crate::config::WideValues) in the opposite order.
    ///
    /// The registers themselves change places, so a client can read and write them as
    /// before. When this is over, they change back.
    WordOrder {
        /// Also changes the two bytes in each register.
        swap_bytes: bool,
    },
    /// Is off, and drops all requests until the end. It then goes on with the other faults.
    /// When it goes off, it loses the answers that a delay still holds back.
    Restart(AfterRestart),
}

/// What a restart does to the registers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterRestart {
    /// They keep their values.
    #[default]
    Keep,
    /// All data gets its initial value again, when the restart begins. The word order stays
    /// as it is at that time.
    Initial,
}

/// The requests that a fault applies to. An empty one matches every request. JSON has no
/// empty one, but leaves the trigger out.
///
/// If it has both a function and an address, both have to match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    /// Requests with this function code. In JSON this is the number.
    #[serde(
        default,
        with = "function_code",
        skip_serializing_if = "Option::is_none"
    )]
    pub function: Option<FunctionCode>,
    /// Requests that touch this address in any data table. It can be anywhere in the range,
    /// and for 0x17 in either one. A request whose length or count is wrong touches none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<u16>,
}

impl Fault {
    fn new(kind: FaultKind) -> Self {
        Self {
            kind,
            trigger: Trigger::default(),
            start: Duration::ZERO,
            end: None,
            note: None,
        }
    }

    /// Drops requests.
    #[must_use]
    pub fn silence() -> Self {
        Self::new(FaultKind::Silence)
    }

    /// Holds each answer back for this time.
    #[must_use]
    pub fn delay(delay: Duration) -> Self {
        Self::random_delay(delay, delay, 0)
    }

    /// Holds each answer back for a random time from `min` to `max`.
    #[must_use]
    pub fn random_delay(min: Duration, max: Duration, seed: u64) -> Self {
        Self::new(FaultKind::Delay { min, max, seed })
    }

    /// Answers with an exception.
    #[must_use]
    pub fn exception(code: ExceptionCode) -> Self {
        Self::new(FaultKind::Exception(code))
    }

    /// Has the words of all values in the opposite order.
    #[must_use]
    pub fn word_order() -> Self {
        Self::new(FaultKind::WordOrder { swap_bytes: false })
    }

    /// Has the words of all values, and the bytes of each word, in the opposite order.
    #[must_use]
    pub fn word_and_byte_order() -> Self {
        Self::new(FaultKind::WordOrder { swap_bytes: true })
    }

    /// Is off from `start` to `end`.
    #[must_use]
    pub fn restart(start: Duration, end: Duration, registers: AfterRestart) -> Self {
        Self::new(FaultKind::Restart(registers))
            .starting_at(start)
            .ending_at(end)
    }

    /// Applies only to requests with this function code.
    #[must_use]
    pub fn on_function(mut self, function: FunctionCode) -> Self {
        self.trigger.function = Some(function);
        self
    }

    /// Applies only to requests that touch this address.
    #[must_use]
    pub fn on_address(mut self, address: u16) -> Self {
        self.trigger.address = Some(address);
        self
    }

    /// Begins at this time after the start of the simulator.
    #[must_use]
    pub fn starting_at(mut self, start: Duration) -> Self {
        self.start = start;
        self
    }

    /// Is over at this time after the start of the simulator.
    #[must_use]
    pub fn ending_at(mut self, end: Duration) -> Self {
        self.end = Some(end);
        self
    }

    pub(crate) fn acts_at(&self, now: Duration) -> bool {
        self.start <= now && !self.is_over_at(now)
    }

    pub(crate) fn is_over_at(&self, now: Duration) -> bool {
        self.end.is_some_and(|end| end <= now)
    }

    /// Checks what one fault can get wrong by itself.
    pub(crate) fn check(&self) -> Result<(), ConfigProblem> {
        if self.end.is_some_and(|end| end <= self.start) {
            return Err(ConfigProblem::EndBeforeStart);
        }
        match self.kind {
            FaultKind::Delay { min, max, .. } if max < min => {
                return Err(ConfigProblem::DelayRange);
            }
            FaultKind::Restart(_) if self.end.is_none() => return Err(ConfigProblem::NoEnd),
            FaultKind::WordOrder { .. } | FaultKind::Restart(_)
                if self.trigger != Trigger::default() =>
            {
                return Err(ConfigProblem::TriggerNotUsed);
            }
            _ => {}
        }
        self.trigger.check()
    }

    /// Whether the two want something else at the same time, for a request that both match.
    ///
    /// A restart goes together with every other kind, because the unit is off then. So does
    /// a delay, which says when the answer comes and not what it is.
    pub(crate) fn contradicts(&self, other: &Self) -> bool {
        let differ = match (self.kind, other.kind) {
            (FaultKind::Silence, FaultKind::Exception(_))
            | (FaultKind::Exception(_), FaultKind::Silence)
            | (FaultKind::Restart(_), FaultKind::Restart(_)) => true,
            (FaultKind::Exception(one), FaultKind::Exception(two)) => one.code() != two.code(),
            // Two lists of random delays drift apart, even from the same seed.
            (FaultKind::Delay { min, max, .. }, FaultKind::Delay { .. }) => {
                self.kind != other.kind || min != max
            }
            (FaultKind::WordOrder { .. }, FaultKind::WordOrder { .. }) => self.kind != other.kind,
            _ => false,
        };
        differ
            && windows_overlap((self.start, self.end), (other.start, other.end))
            && self.trigger.overlaps(&other.trigger)
    }
}

/// Whether two times have a moment in common. An end does not belong to its time.
pub(crate) fn windows_overlap(
    (one_start, one_end): (Duration, Option<Duration>),
    (two_start, two_end): (Duration, Option<Duration>),
) -> bool {
    one_end.is_none_or(|end| two_start < end) && two_end.is_none_or(|end| one_start < end)
}

impl Trigger {
    /// Whether the fault applies to this request.
    pub(crate) fn matches(&self, pdu: &[u8]) -> bool {
        self.function
            .is_none_or(|function| pdu.first() == Some(&function.code()))
            && self.address.is_none_or(|address| touches(pdu, address))
    }

    fn check(&self) -> Result<(), ConfigProblem> {
        let Some(function) = self.function else {
            return Ok(());
        };
        if FunctionCode::from_raw(function.code()).is_none() {
            return Err(ConfigProblem::Trigger("a function code is 1 to 127"));
        }
        if self.address.is_some() && longest_range(function).is_none() {
            return Err(ConfigProblem::Trigger("this function has no data address"));
        }
        Ok(())
    }

    /// Whether a request can match both. Each of them can match one.
    fn overlaps(&self, other: &Self) -> bool {
        let function = match (self.function, other.function) {
            (Some(one), Some(two)) if one.code() != two.code() => return false,
            (one, two) => one.or(two),
        };
        // Without a function there is 0x17, whose two ranges can be anywhere.
        let Some(function) = function else {
            return true;
        };
        match (self.address, other.address, longest_range(function)) {
            (None, None, _) => true,
            (_, _, None) => false,
            (Some(one), Some(two), Some(longest)) => {
                function.code() == FunctionCode::ReadWriteMultipleRegisters.code()
                    || one.abs_diff(two) < longest
            }
            _ => true,
        }
    }
}

/// The most data addresses that one range of a request can have, or `None` for a function
/// that has no data address.
fn longest_range(function: FunctionCode) -> Option<u16> {
    match FunctionCode::from_raw(function.code())? {
        FunctionCode::ReadCoils => Some(MAX_READ_COILS),
        FunctionCode::ReadDiscreteInputs => Some(MAX_READ_DISCRETE_INPUTS),
        FunctionCode::ReadHoldingRegisters | FunctionCode::ReadInputRegisters => {
            Some(MAX_READ_REGISTERS)
        }
        FunctionCode::WriteMultipleCoils => Some(MAX_WRITE_COILS),
        FunctionCode::WriteMultipleRegisters => Some(MAX_WRITE_REGISTERS),
        FunctionCode::ReadWriteMultipleRegisters => Some(MAX_RW_READ_REGISTERS),
        FunctionCode::WriteSingleCoil
        | FunctionCode::WriteSingleRegister
        | FunctionCode::MaskWriteRegister
        | FunctionCode::ReadFifoQueue => Some(1),
        _ => None,
    }
}

/// Whether a request reads or writes this address. The codec refuses one with a wrong length
/// or count.
fn touches(pdu: &[u8], address: u16) -> bool {
    let Ok(request) = decode_request(pdu) else {
        return false;
    };
    let within = |start: Address, count: Quantity| {
        address
            .checked_sub(start.0)
            .is_some_and(|offset| offset < count.0)
    };
    match request {
        RequestPdu::ReadCoils(it) => within(it.address, it.quantity),
        RequestPdu::ReadDiscreteInputs(it) => within(it.address, it.quantity),
        RequestPdu::ReadHoldingRegisters(it) => within(it.address, it.quantity),
        RequestPdu::ReadInputRegisters(it) => within(it.address, it.quantity),
        RequestPdu::WriteMultipleCoils(it) => within(it.address, it.quantity),
        RequestPdu::WriteMultipleRegisters(it) => within(it.address, it.quantity),
        RequestPdu::ReadWriteMultipleRegisters(it) => {
            within(it.read_address, it.read_quantity) || within(it.write_address, it.write_quantity)
        }
        RequestPdu::WriteSingleCoil(it) => it.address.0 == address,
        RequestPdu::WriteSingleRegister(it) => it.address.0 == address,
        RequestPdu::MaskWriteRegister(it) => it.address.0 == address,
        RequestPdu::ReadFifoQueue(it) => it.fifo_pointer_address.0 == address,
        _ => false,
    }
}

/// A fault in JSON. All kinds share one object, whose `type` says which fields it can have.
/// Serde checks the fields of a tagged enum less strictly, and loses the place of an error.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FaultForm {
    #[serde(rename = "type")]
    kind: Option<KindForm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger: Option<Object<Trigger>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delay_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_delay_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    swap_bytes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registers: Option<AfterRestart>,
    #[serde(with = "millis", skip_serializing_if = "is_zero")]
    start_ms: Duration,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum KindForm {
    Silence,
    Delay,
    Exception,
    WordOrder,
    Restart,
}

impl KindForm {
    const fn name(self) -> &'static str {
        match self {
            Self::Silence => "silence",
            Self::Delay => "delay",
            Self::Exception => "exception",
            Self::WordOrder => "word_order",
            Self::Restart => "restart",
        }
    }
}

impl TryFrom<FaultForm> for Fault {
    type Error = String;

    fn try_from(form: FaultForm) -> Result<Self, String> {
        let kind = form.kind.ok_or("missing field `type`")?;
        for (field, is_there, belongs) in [
            (
                "trigger",
                form.trigger.is_some(),
                !matches!(kind, KindForm::WordOrder | KindForm::Restart),
            ),
            ("delay_ms", form.delay_ms.is_some(), kind == KindForm::Delay),
            (
                "max_delay_ms",
                form.max_delay_ms.is_some(),
                kind == KindForm::Delay,
            ),
            ("seed", form.seed.is_some(), kind == KindForm::Delay),
            ("code", form.code.is_some(), kind == KindForm::Exception),
            (
                "swap_bytes",
                form.swap_bytes.is_some(),
                kind == KindForm::WordOrder,
            ),
            (
                "registers",
                form.registers.is_some(),
                kind == KindForm::Restart,
            ),
        ] {
            if is_there && !belongs {
                let kind = kind.name();
                return Err(format!("a fault of type `{kind}` has no field `{field}`"));
            }
        }
        // An empty one is a mistake, and would match every request.
        if let Some(Object(trigger)) = &form.trigger
            && *trigger == Trigger::default()
        {
            return Err(String::from(
                "`trigger` needs `function` or `address`. Leave it out for every request",
            ));
        }
        let missing = |field| format!("a fault of type `{}` needs `{field}`", kind.name());
        let kind = match kind {
            KindForm::Silence => FaultKind::Silence,
            KindForm::Delay => {
                let min = form.delay_ms.ok_or_else(|| missing("delay_ms"))?;
                if form.seed.is_some() && form.max_delay_ms.is_none() {
                    return Err(String::from("`seed` needs `max_delay_ms`"));
                }
                FaultKind::Delay {
                    min: Duration::from_millis(min),
                    max: Duration::from_millis(form.max_delay_ms.unwrap_or(min)),
                    seed: form.seed.unwrap_or_default(),
                }
            }
            KindForm::Exception => FaultKind::Exception(ExceptionCode::from_raw(
                form.code.ok_or_else(|| missing("code"))?,
            )),
            KindForm::WordOrder => FaultKind::WordOrder {
                swap_bytes: form.swap_bytes.unwrap_or_default(),
            },
            KindForm::Restart => {
                form.end_ms.ok_or_else(|| missing("end_ms"))?;
                FaultKind::Restart(form.registers.unwrap_or_default())
            }
        };
        Ok(Self {
            kind,
            trigger: form.trigger.map_or_default(|Object(it)| it),
            start: form.start_ms,
            end: form.end_ms.map(Duration::from_millis),
            note: form.note,
        })
    }
}

impl From<Fault> for FaultForm {
    fn from(fault: Fault) -> Self {
        let mut form = Self {
            trigger: (fault.trigger != Trigger::default()).then_some(Object(fault.trigger)),
            start_ms: fault.start,
            end_ms: fault.end.map(whole_millis),
            note: fault.note,
            ..Self::default()
        };
        form.kind = Some(match fault.kind {
            FaultKind::Silence => KindForm::Silence,
            FaultKind::Delay { min, max, seed } => {
                form.delay_ms = Some(whole_millis(min));
                if max != min {
                    form.max_delay_ms = Some(whole_millis(max));
                    form.seed = Some(seed);
                }
                KindForm::Delay
            }
            FaultKind::Exception(code) => {
                form.code = Some(code.code());
                KindForm::Exception
            }
            FaultKind::WordOrder { swap_bytes } => {
                form.swap_bytes = Some(swap_bytes);
                KindForm::WordOrder
            }
            FaultKind::Restart(registers) => {
                form.registers = Some(registers);
                KindForm::Restart
            }
        });
        form
    }
}

fn whole_millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn is_zero(time: &Duration) -> bool {
    time.is_zero()
}

/// Times are whole milliseconds in the configuration.
pub(crate) mod millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(
        time: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(super::whole_millis(*time))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        u64::deserialize(deserializer).map(Duration::from_millis)
    }
}

/// A function code is its number in the configuration.
mod function_code {
    use rusty_modbus_types::FunctionCode;
    use serde::de::{Error, Unexpected};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[expect(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes a reference"
    )]
    pub(super) fn serialize<S: Serializer>(
        function: &Option<FunctionCode>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        function.map(FunctionCode::code).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<FunctionCode>, D::Error> {
        let Some(code) = Option::<u8>::deserialize(deserializer)? else {
            return Ok(None);
        };
        FunctionCode::from_raw(code).map(Some).ok_or_else(|| {
            let code = Unexpected::Unsigned(code.into());
            D::Error::invalid_value(code, &"a function code, 1 to 127")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: u16 = 100;

    fn on_address(pdu: &[u8]) -> bool {
        Fault::silence().on_address(ADDRESS).trigger.matches(pdu)
    }

    #[test]
    fn an_address_matches_anywhere_in_the_range_of_a_request() {
        // The last address, the one after it, and the same for the first one.
        for function in [0x01, 0x02, 0x03, 0x04] {
            assert!(on_address(&[function, 0, 91, 0, 10]), "{function:#04X}");
            assert!(!on_address(&[function, 0, 90, 0, 10]), "{function:#04X}");
            assert!(on_address(&[function, 0, 100, 0, 10]), "{function:#04X}");
            assert!(!on_address(&[function, 0, 101, 0, 10]), "{function:#04X}");
        }
        assert!(on_address(&[0x0F, 0, 99, 0, 2, 1, 0]));
        assert!(!on_address(&[0x0F, 0, 98, 0, 2, 1, 0]));
        assert!(on_address(&[0x10, 0, 99, 0, 2, 4, 0, 1, 0, 2]));
        assert!(!on_address(&[0x10, 0, 98, 0, 2, 4, 0, 1, 0, 2]));
        for single in [
            &[0x05, 0, 100, 0xFF, 0][..],
            &[0x06, 0, 100, 0, 7],
            &[0x16, 0, 100, 0, 0, 0, 0],
            &[0x18, 0, 100],
        ] {
            assert!(on_address(single), "{single:?}");
            let mut next = single.to_vec();
            next[2] = 101;
            assert!(!on_address(&next), "{next:?}");
        }
        // The address in the last register that there is, with a range that goes past it.
        let trigger = Fault::silence().on_address(u16::MAX).trigger;
        assert!(trigger.matches(&[0x03, 0xFF, 0xFF, 0, 2]));
    }

    #[test]
    fn an_address_matches_in_both_ranges_of_0x17() {
        let request = |read: u8, write: u8| [0x17, 0, read, 0, 2, 0, write, 0, 1, 2, 0, 0];
        assert!(on_address(&request(99, 0)));
        assert!(on_address(&request(0, 100)));
        assert!(!on_address(&request(98, 99)));
        assert!(!on_address(&request(101, 101)));
    }

    #[test]
    fn a_request_without_an_address_or_with_a_wrong_count_touches_none() {
        for pdu in [
            &[][..],
            &[0x07],
            &[0x2B, 0x0E, 0x01, 0x00],
            &[0x41, 0, 100, 0, 1],
            // A file record is not a data address.
            &[0x14, 7, 6, 0, 100, 0, 100, 0, 1],
            // Too short, no registers, and too many of them.
            &[0x03, 0, 100, 0],
            &[0x03, 0, 100, 0, 0],
            &[0x03, 0, 100, 0, 126],
            // The other range of 0x17 has no registers, but the one that matches is right.
            &[0x17, 0, 100, 0, 1, 0, 0, 0, 0, 0],
        ] {
            assert!(!on_address(pdu), "{pdu:?}");
            assert!(Trigger::default().matches(pdu), "{pdu:?}");
        }
    }

    #[test]
    fn a_function_and_an_address_both_have_to_match() {
        let trigger = Fault::silence()
            .on_function(FunctionCode::ReadHoldingRegisters)
            .on_address(ADDRESS)
            .trigger;
        assert!(trigger.matches(&[0x03, 0, 100, 0, 1]));
        assert!(!trigger.matches(&[0x04, 0, 100, 0, 1]));
        assert!(!trigger.matches(&[0x03, 0, 101, 0, 1]));
    }

    #[test]
    fn triggers_overlap_if_one_request_can_match_both() {
        use FunctionCode::{
            ReadCoils, ReadHoldingRegisters, WriteMultipleCoils, WriteMultipleRegisters,
            WriteSingleRegister,
        };
        let on =
            |function: Option<FunctionCode>, address: Option<u16>| Trigger { function, address };
        let holding = Some(ReadHoldingRegisters);
        for (one, two, overlap) in [
            (on(None, None), on(holding, Some(5)), true),
            (on(holding, None), on(Some(ReadCoils), None), false),
            (on(holding, Some(5)), on(None, Some(129)), true),
            (on(holding, Some(5)), on(None, Some(130)), false),
            (on(Some(ReadCoils), Some(5)), on(None, Some(2004)), true),
            (on(Some(ReadCoils), Some(5)), on(None, Some(2005)), false),
            (
                on(Some(WriteSingleRegister), Some(5)),
                on(None, Some(6)),
                false,
            ),
            (
                on(Some(WriteSingleRegister), Some(5)),
                on(None, Some(5)),
                true,
            ),
            // The longest write has two registers less than the longest read.
            (
                on(Some(WriteMultipleRegisters), Some(5)),
                on(None, Some(127)),
                true,
            ),
            (
                on(Some(WriteMultipleRegisters), Some(5)),
                on(None, Some(128)),
                false,
            ),
            (
                on(Some(WriteMultipleCoils), Some(5)),
                on(None, Some(1972)),
                true,
            ),
            (
                on(Some(WriteMultipleCoils), Some(5)),
                on(None, Some(1973)),
                false,
            ),
            // One range of 0x17 can touch the first address and the other one the second.
            (on(None, Some(5)), on(None, Some(50_000)), true),
            (
                on(Some(FunctionCode::ReadWriteMultipleRegisters), Some(5)),
                on(None, Some(50_000)),
                true,
            ),
            // No request with this function has an address.
            (
                on(Some(FunctionCode::ReportServerId), None),
                on(None, Some(5)),
                false,
            ),
        ] {
            assert_eq!(one.overlaps(&two), overlap, "{one:?} and {two:?}");
            assert_eq!(two.overlaps(&one), overlap, "{two:?} and {one:?}");
        }
    }

    #[test]
    fn an_end_does_not_belong_to_its_time() {
        let second = Duration::from_secs;
        let fault = Fault::silence().starting_at(second(1)).ending_at(second(2));
        assert!(!fault.acts_at(Duration::from_nanos(999_999_999)));
        assert!(fault.acts_at(second(1)));
        assert!(fault.acts_at(Duration::from_nanos(1_999_999_999)));
        assert!(!fault.acts_at(second(2)));

        let window = |start, end: Option<u64>| (second(start), end.map(second));
        for (one, two, overlap) in [
            (window(1, Some(2)), window(2, Some(3)), false),
            (window(1, Some(3)), window(2, Some(4)), true),
            (window(1, None), window(5, Some(6)), true),
            (window(1, Some(5)), window(5, None), false),
        ] {
            assert_eq!(windows_overlap(one, two), overlap, "{one:?} and {two:?}");
            assert_eq!(windows_overlap(two, one), overlap, "{two:?} and {one:?}");
        }
    }
}
