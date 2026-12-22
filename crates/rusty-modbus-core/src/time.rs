//! Time as the host passes it in.
//!
//! The crate reads no clock. Each call takes `now`, and all that counts is the
//! difference between two of them. Both types hold nanoseconds in a `u64`, which
//! lasts 584 years, so arithmetic saturates and never fails.

use core::num::TryFromIntError;

/// A moment on the host's monotonic clock, in nanoseconds since any fixed start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(u64);

impl Instant {
    /// The moment `nanos` nanoseconds after the start.
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    /// Nanoseconds since the start.
    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// The moment `duration` later, or the last one there is.
    #[must_use]
    pub const fn saturating_add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(duration.0))
    }

    /// The time since `earlier`, or zero if that is the later one.
    #[must_use]
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration(self.0.saturating_sub(earlier.0))
    }
}

/// A length of time in nanoseconds.
///
/// [`core::time::Duration`] converts to and from it for use in configuration.
/// Those conversions divide, so they have no place where frames are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Duration(u64);

impl Duration {
    /// A length of `nanos` nanoseconds.
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    /// The length in nanoseconds.
    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }
}

impl TryFrom<core::time::Duration> for Duration {
    type Error = TryFromIntError;

    fn try_from(duration: core::time::Duration) -> Result<Self, Self::Error> {
        u64::try_from(duration.as_nanos()).map(Self)
    }
}

impl From<Duration> for core::time::Duration {
    fn from(duration: Duration) -> Self {
        Self::from_nanos(duration.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_start_at_zero_and_arithmetic_saturates() {
        let zero = Instant::from_nanos(0);
        let seven = zero.saturating_add(Duration::from_nanos(7));

        assert_eq!(zero.as_nanos(), 0);
        assert_eq!(seven, Instant::from_nanos(7));
        assert_eq!(
            seven.saturating_duration_since(zero),
            Duration::from_nanos(7)
        );
        assert_eq!(
            zero.saturating_duration_since(seven),
            Duration::from_nanos(0)
        );
        assert_eq!(
            Instant::from_nanos(u64::MAX - 1).saturating_add(Duration::from_nanos(2)),
            Instant::from_nanos(u64::MAX)
        );
    }

    #[test]
    fn durations_convert_up_to_the_last_nanosecond_that_fits() {
        let longest = core::time::Duration::from_nanos(u64::MAX);
        let converted = Duration::try_from(longest).unwrap();

        assert_eq!(converted, Duration::from_nanos(u64::MAX));
        assert_eq!(core::time::Duration::from(converted), longest);
        assert!(Duration::try_from(longest + core::time::Duration::from_nanos(1)).is_err());
        assert!(Duration::try_from(core::time::Duration::from_secs(u64::MAX)).is_err());
    }
}
