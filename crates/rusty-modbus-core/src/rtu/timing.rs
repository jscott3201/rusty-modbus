//! The silent intervals of a serial line.

use core::fmt;
use core::num::NonZeroU32;

use crate::time::Duration;

/// The highest baud rate at which the intervals follow the character time. Above
/// it they are fixed.
pub const MAX_CALCULATED_BAUD: u32 = 19_200;

const FIXED_T1_5: Duration = Duration::from_nanos(750_000);
const FIXED_T3_5: Duration = Duration::from_nanos(1_750_000);

/// The number of bits that one character takes on the line, with its start,
/// parity and stop bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CharacterBits {
    /// 10 bits, as in 8N1.
    Ten,
    /// 11 bits, as in 8E1, 8O1 and 8N2.
    Eleven,
}

impl CharacterBits {
    const fn count(self) -> u64 {
        match self {
            Self::Ten => 10,
            Self::Eleven => 11,
        }
    }
}

/// The time that one character takes on the line, rounded up.
#[must_use]
pub const fn character_time(baud: NonZeroU32, bits: CharacterBits) -> Duration {
    half_characters(2, baud, bits)
}

/// The time of `halves` half characters, rounded up to whole nanoseconds.
const fn half_characters(halves: u64, baud: NonZeroU32, bits: CharacterBits) -> Duration {
    const HALF_SECOND: u64 = 500_000_000;
    let nanos = halves * bits.count() * HALF_SECOND;
    Duration::from_nanos(nanos.div_ceil(baud.get() as u64))
}

/// The intervals t1.5 and t3.5, with 0 < t1.5 < t3.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    t1_5: Duration,
    t3_5: Duration,
}

impl Timing {
    /// Takes intervals that the host has chosen.
    ///
    /// # Errors
    ///
    /// Returns [`TimingError`] unless 0 < t1.5 < t3.5.
    pub const fn new(t1_5: Duration, t3_5: Duration) -> Result<Self, TimingError> {
        if t1_5.as_nanos() == 0 || t1_5.as_nanos() >= t3_5.as_nanos() {
            return Err(TimingError::InvalidTiming);
        }
        Ok(Self { t1_5, t3_5 })
    }

    /// The intervals for a line, as the serial guide V1.02 §2.5.1.1 has them.
    ///
    /// Up to [`MAX_CALCULATED_BAUD`] they are 1.5 and 3.5 character times, each
    /// rounded up on its own. Above it they are 750 microseconds and 1.75
    /// milliseconds.
    #[must_use]
    pub const fn for_line(baud: NonZeroU32, bits: CharacterBits) -> Self {
        if baud.get() > MAX_CALCULATED_BAUD {
            return Self {
                t1_5: FIXED_T1_5,
                t3_5: FIXED_T3_5,
            };
        }
        Self {
            t1_5: half_characters(3, baud, bits),
            t3_5: half_characters(7, baud, bits),
        }
    }

    /// The longest silence allowed inside a frame.
    #[must_use]
    pub const fn t1_5(self) -> Duration {
        self.t1_5
    }

    /// The shortest silence between two frames.
    #[must_use]
    pub const fn t3_5(self) -> Duration {
        self.t3_5
    }
}

/// Why intervals cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimingError {
    /// The intervals do not satisfy 0 < t1.5 < t3.5.
    InvalidTiming,
}

impl fmt::Display for TimingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTiming => f.write_str("RTU timing must satisfy 0 < t1.5 < t3.5"),
        }
    }
}

impl core::error::Error for TimingError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(baud: u32, bits: CharacterBits) -> [u64; 3] {
        let baud = NonZeroU32::new(baud).unwrap();
        let timing = Timing::for_line(baud, bits);
        [
            character_time(baud, bits).as_nanos(),
            timing.t1_5().as_nanos(),
            timing.t3_5().as_nanos(),
        ]
    }

    #[test]
    fn intervals_follow_the_character_length_and_round_up() {
        use CharacterBits::{Eleven, Ten};

        assert_eq!(line(9_600, Eleven), [1_145_834, 1_718_750, 4_010_417]);
        assert_eq!(line(9_600, Ten), [1_041_667, 1_562_500, 3_645_834]);
        assert_eq!(line(19_200, Eleven), [572_917, 859_375, 2_005_209]);
        assert_eq!(line(19_200, Ten), [520_834, 781_250, 1_822_917]);
        // Each is rounded on its own: 1.5 and 3.5 times the first are longer.
        assert_eq!(line(12_345, Eleven), [891_050, 1_336_574, 3_118_672]);
        assert_eq!(
            line(1, Eleven),
            [11_000_000_000, 16_500_000_000, 38_500_000_000]
        );
    }

    #[test]
    fn intervals_are_fixed_above_19200() {
        for bits in [CharacterBits::Ten, CharacterBits::Eleven] {
            for baud in [19_201, 115_200, u32::MAX] {
                assert_eq!(line(baud, bits)[1..], [750_000, 1_750_000]);
            }
        }
        assert_eq!(line(19_201, CharacterBits::Eleven)[0], 572_887);
        assert_eq!(line(u32::MAX, CharacterBits::Eleven)[0], 3);
    }

    #[test]
    fn chosen_intervals_must_be_in_order() {
        let new = |t1_5, t3_5| Timing::new(Duration::from_nanos(t1_5), Duration::from_nanos(t3_5));

        for (t1_5, t3_5) in [(0, 2), (2, 2), (3, 2), (u64::MAX, u64::MAX)] {
            assert_eq!(new(t1_5, t3_5), Err(TimingError::InvalidTiming));
        }
        let timing = new(1, 2).unwrap();
        assert_eq!(timing.t1_5().as_nanos(), 1);
        assert_eq!(timing.t3_5().as_nanos(), 2);
    }
}
