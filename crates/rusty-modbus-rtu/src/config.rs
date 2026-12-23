//! RTU serial port configuration.

use std::num::NonZeroU32;
use std::time::Duration;

use rusty_modbus_core::rtu::{CharacterBits, MAX_CALCULATED_BAUD, Timing, character_time};

use crate::error::RtuConfigError;

/// Parity checking mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parity {
    /// No parity bit.
    None,
    /// Even parity.
    Even,
    /// Odd parity.
    Odd,
}

/// Number of stop bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopBits {
    /// One stop bit.
    One,
    /// Two stop bits.
    Two,
}

/// The character formats of an RTU line. Each has eight data bits.
///
/// The serial guide asks for 11 bits per character, which 8N1 does not have. Many
/// devices use it all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RtuSerialFormat {
    /// Even parity and one stop bit (8E1), 11 bits. The default of the serial guide.
    EightEvenOne,
    /// Odd parity and one stop bit (8O1), 11 bits.
    EightOddOne,
    /// No parity and two stop bits (8N2), 11 bits.
    EightNoneTwo,
    /// No parity and one stop bit (8N1), 10 bits.
    EightNoneOne,
}

/// The quiet time that [`RtuConfig::new`] sets, or t3.5 if that is longer.
const DEFAULT_QUIET_TIME: Duration = Duration::from_millis(200);
/// The turnaround time that [`RtuConfig::new`] sets.
const DEFAULT_TURNAROUND_TIME: Duration = Duration::from_millis(100);

/// Configuration of a serial port for Modbus RTU.
///
/// The baud rate and the character format have no default, because they must be those
/// of the devices on the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtuConfig {
    baud_rate: NonZeroU32,
    serial_format: RtuSerialFormat,
    response_timeout: Duration,
    quiet_time: Duration,
    turnaround_time: Duration,
}

impl RtuConfig {
    /// Construct an RTU configuration.
    ///
    /// `response_timeout` is the time for an answer to arrive in full. It counts from the
    /// moment at which the last byte of the request has left, so it has to cover the
    /// slowest device on the line and the longest answer at this baud rate.
    ///
    /// The quiet time is 200 ms, or t3.5 if that is longer, and the turnaround time is
    /// 100 ms. [`with_quiet_time`](Self::with_quiet_time) and
    /// [`with_turnaround_time`](Self::with_turnaround_time) change them.
    ///
    /// In `ModbusClient`, `ClientConfig::timeout` limits a whole attempt: the wait for the
    /// line, the sending and the answer. After a fault, a request can wait for the line for
    /// the response timeout and the quiet time together. Set `ClientConfig::timeout` above
    /// that and one more response timeout, or a request that follows a fault can time out
    /// before it is sent.
    ///
    /// # Errors
    ///
    /// Returns [`RtuConfigError::ZeroBaudRate`] when `baud_rate` is zero.
    pub fn new(
        baud_rate: u32,
        serial_format: RtuSerialFormat,
        response_timeout: Duration,
    ) -> Result<Self, RtuConfigError> {
        let baud_rate = NonZeroU32::new(baud_rate).ok_or(RtuConfigError::ZeroBaudRate)?;
        let config = Self {
            baud_rate,
            serial_format,
            response_timeout,
            quiet_time: DEFAULT_QUIET_TIME,
            turnaround_time: DEFAULT_TURNAROUND_TIME,
        };
        Ok(Self {
            quiet_time: DEFAULT_QUIET_TIME.max(config.resolve().t3_5()),
            ..config
        })
    }

    /// Set the quiet time: how long the line must be silent after a fault before the next
    /// request goes out.
    ///
    /// Faults are no answer in time, a bad frame, a frame that does not answer the request,
    /// a request that was not sent to its end, and bytes that no request has asked for.
    /// RTU has no request number, so an answer that comes after the quiet time can be
    /// taken for the answer to the next request.
    ///
    /// - It must be longer than the port takes to deliver bytes. A USB adapter can hold them
    ///   for 16 ms or more, and a serial server on a network for longer.
    /// - A longer one protects against devices that answer later.
    /// - It is the price of a fault. Each request to a dead device takes the response
    ///   timeout and the quiet time from the others on the line.
    ///
    /// # Errors
    ///
    /// Returns [`RtuConfigError::QuietTimeTooShort`] when `quiet_time` is below t3.5.
    pub fn with_quiet_time(self, quiet_time: Duration) -> Result<Self, RtuConfigError> {
        let t3_5 = self.resolve().t3_5();
        if quiet_time < t3_5 {
            return Err(RtuConfigError::QuietTimeTooShort { quiet_time, t3_5 });
        }
        Ok(Self { quiet_time, ..self })
    }

    /// Set the turnaround time: how long the next request waits after a request that gets
    /// no answer, from the end of sending. The devices use this time to do what a broadcast
    /// says.
    ///
    /// Those requests are broadcasts and FC 0x08 sub-function 0x0004. The t3.5 between two
    /// frames also holds after them.
    ///
    /// In `ModbusClient`, `ClientConfig::timeout` has to be longer than this time and the
    /// response timeout together.
    #[must_use]
    pub const fn with_turnaround_time(self, turnaround_time: Duration) -> Self {
        Self {
            turnaround_time,
            ..self
        }
    }

    /// Return the configured baud rate in bits per second.
    #[must_use]
    pub const fn baud_rate(&self) -> u32 {
        self.baud_rate.get()
    }

    /// Return the character format.
    #[must_use]
    pub const fn serial_format(&self) -> RtuSerialFormat {
        self.serial_format
    }

    /// Return the time for an answer, from the end of sending.
    #[must_use]
    pub const fn response_timeout(&self) -> Duration {
        self.response_timeout
    }

    /// Return how long the line must be silent after a fault.
    #[must_use]
    pub const fn quiet_time(&self) -> Duration {
        self.quiet_time
    }

    /// Return how long the next request waits after one that gets no answer.
    #[must_use]
    pub const fn turnaround_time(&self) -> Duration {
        self.turnaround_time
    }

    /// Resolve this configuration to concrete port settings and RTU timers.
    #[must_use]
    pub fn resolve(&self) -> ResolvedRtuConfig {
        ResolvedRtuConfig::from(self)
    }
}

/// Rule used to derive the resolved RTU t1.5 and t3.5 timers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtuTimingMode {
    /// Timers are calculated from 1.5 and 3.5 character times.
    CharacterCalculated,
    /// Timers use the recommended fixed values for baud rates above 19,200.
    FixedHighSpeedRecommendation,
}

/// Concrete settings and timers derived from an [`RtuConfig`].
///
/// Nanosecond timing values are rounded toward longer intervals. The t1.5 and
/// t3.5 values are calculated independently from the baud rate, so rounding the
/// character time cannot shorten either interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRtuConfig {
    baud_rate: u32,
    serial_format: RtuSerialFormat,
    parity: Parity,
    stop_bits: StopBits,
    response_timeout: Duration,
    quiet_time: Duration,
    turnaround_time: Duration,
    character_time: Duration,
    timing: Timing,
    timing_mode: RtuTimingMode,
}

impl ResolvedRtuConfig {
    /// Return the baud rate in bits per second.
    #[must_use]
    pub const fn baud_rate(&self) -> u32 {
        self.baud_rate
    }

    /// Return the character format.
    #[must_use]
    pub const fn serial_format(&self) -> RtuSerialFormat {
        self.serial_format
    }

    /// Return the concrete parity setting for the serial driver.
    #[must_use]
    pub const fn parity(&self) -> Parity {
        self.parity
    }

    /// Return the concrete stop-bit setting for the serial driver.
    #[must_use]
    pub const fn stop_bits(&self) -> StopBits {
        self.stop_bits
    }

    /// Return the time for an answer, from the end of sending.
    #[must_use]
    pub const fn response_timeout(&self) -> Duration {
        self.response_timeout
    }

    /// Return how long the line must be silent after a fault.
    #[must_use]
    pub const fn quiet_time(&self) -> Duration {
        self.quiet_time
    }

    /// Return how long the next request waits after one that gets no answer.
    #[must_use]
    pub const fn turnaround_time(&self) -> Duration {
        self.turnaround_time
    }

    /// Return the time of one character with its real length of 10 or 11 bits, rounded
    /// up to whole nanoseconds.
    #[must_use]
    pub const fn character_time(&self) -> Duration {
        self.character_time
    }

    /// Return t1.5, rounded up to whole nanoseconds when character-calculated.
    #[must_use]
    pub const fn t1_5(&self) -> Duration {
        Duration::from_nanos(self.timing.t1_5().as_nanos())
    }

    /// Return t3.5, rounded up to whole nanoseconds when character-calculated.
    #[must_use]
    pub const fn t3_5(&self) -> Duration {
        Duration::from_nanos(self.timing.t3_5().as_nanos())
    }

    /// Return t1.5 and t3.5 as the timed assembler of the core takes them.
    #[must_use]
    pub const fn timing(&self) -> Timing {
        self.timing
    }

    /// Return the rule used to select t1.5 and t3.5.
    #[must_use]
    pub const fn timing_mode(&self) -> RtuTimingMode {
        self.timing_mode
    }
}

impl From<&RtuConfig> for ResolvedRtuConfig {
    fn from(config: &RtuConfig) -> Self {
        let baud_rate = config.baud_rate();
        let (parity, stop_bits, character_bits) = match config.serial_format() {
            RtuSerialFormat::EightEvenOne => (Parity::Even, StopBits::One, CharacterBits::Eleven),
            RtuSerialFormat::EightOddOne => (Parity::Odd, StopBits::One, CharacterBits::Eleven),
            RtuSerialFormat::EightNoneTwo => (Parity::None, StopBits::Two, CharacterBits::Eleven),
            RtuSerialFormat::EightNoneOne => (Parity::None, StopBits::One, CharacterBits::Ten),
        };
        let timing_mode = if baud_rate <= MAX_CALCULATED_BAUD {
            RtuTimingMode::CharacterCalculated
        } else {
            RtuTimingMode::FixedHighSpeedRecommendation
        };

        Self {
            baud_rate,
            serial_format: config.serial_format(),
            parity,
            stop_bits,
            response_timeout: config.response_timeout(),
            quiet_time: config.quiet_time(),
            turnaround_time: config.turnaround_time(),
            character_time: character_time(config.baud_rate, character_bits).into(),
            timing: Timing::for_line(config.baud_rate, character_bits),
            timing_mode,
        }
    }
}

impl From<RtuConfig> for ResolvedRtuConfig {
    fn from(config: RtuConfig) -> Self {
        Self::from(&config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(1);

    fn resolve(baud_rate: u32, format: RtuSerialFormat) -> ResolvedRtuConfig {
        RtuConfig::new(baud_rate, format, TIMEOUT)
            .unwrap()
            .resolve()
    }

    /// The character time, t1.5 and t3.5 in nanoseconds.
    fn times(config: &ResolvedRtuConfig) -> [u128; 3] {
        [config.character_time(), config.t1_5(), config.t3_5()].map(|time| time.as_nanos())
    }

    #[test]
    fn a_configuration_keeps_its_values() {
        let config = RtuConfig::new(38_400, RtuSerialFormat::EightOddOne, 2 * TIMEOUT).unwrap();
        assert_eq!(config.baud_rate(), 38_400);
        assert_eq!(config.serial_format(), RtuSerialFormat::EightOddOne);
        assert_eq!(config.response_timeout(), 2 * TIMEOUT);

        let resolved = config.resolve();
        assert_eq!(resolved.baud_rate(), 38_400);
        assert_eq!(resolved.serial_format(), RtuSerialFormat::EightOddOne);
        assert_eq!(resolved.response_timeout(), 2 * TIMEOUT);
    }

    #[test]
    fn a_zero_baud_rate_is_refused() {
        assert_eq!(
            RtuConfig::new(0, RtuSerialFormat::EightEvenOne, TIMEOUT),
            Err(RtuConfigError::ZeroBaudRate)
        );
    }

    #[test]
    fn timers_follow_the_real_character_length() {
        let bits_11 = [1_145_834, 1_718_750, 4_010_417];
        let bits_10 = [1_041_667, 1_562_500, 3_645_834];
        for (format, parity, stop_bits, expected) in [
            (
                RtuSerialFormat::EightEvenOne,
                Parity::Even,
                StopBits::One,
                bits_11,
            ),
            (
                RtuSerialFormat::EightOddOne,
                Parity::Odd,
                StopBits::One,
                bits_11,
            ),
            (
                RtuSerialFormat::EightNoneTwo,
                Parity::None,
                StopBits::Two,
                bits_11,
            ),
            (
                RtuSerialFormat::EightNoneOne,
                Parity::None,
                StopBits::One,
                bits_10,
            ),
        ] {
            let resolved = resolve(9_600, format);
            assert_eq!(resolved.parity(), parity);
            assert_eq!(resolved.stop_bits(), stop_bits);
            assert_eq!(times(&resolved), expected, "{format:?}");
            assert_eq!(resolved.timing_mode(), RtuTimingMode::CharacterCalculated);
        }
    }

    #[test]
    fn each_timer_is_rounded_up_on_its_own() {
        let resolved = resolve(12_345, RtuSerialFormat::EightOddOne);
        assert_eq!(times(&resolved), [891_050, 1_336_574, 3_118_672]);
        assert_ne!(resolved.t1_5(), resolved.character_time().mul_f64(1.5));
        assert_ne!(resolved.t3_5(), resolved.character_time().mul_f64(3.5));
    }

    #[test]
    fn timers_are_fixed_above_19200() {
        let slow = resolve(19_200, RtuSerialFormat::EightNoneTwo);
        assert_eq!(times(&slow), [572_917, 859_375, 2_005_209]);
        assert_eq!(slow.timing_mode(), RtuTimingMode::CharacterCalculated);

        for (baud_rate, character_time) in [(19_201, 572_887), (u32::MAX, 3)] {
            let fast = resolve(baud_rate, RtuSerialFormat::EightNoneTwo);
            assert_eq!(times(&fast), [character_time, 750_000, 1_750_000]);
            assert_eq!(
                fast.timing_mode(),
                RtuTimingMode::FixedHighSpeedRecommendation
            );
        }
    }

    #[test]
    fn resolved_timing_is_what_the_getters_return() {
        let resolved = resolve(19_200, RtuSerialFormat::EightEvenOne);
        let timing = resolved.timing();

        assert_eq!(Duration::from(timing.t1_5()), resolved.t1_5());
        assert_eq!(Duration::from(timing.t3_5()), resolved.t3_5());
    }
}
