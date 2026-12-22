//! Numbers that may be integers or floats.

use core::cmp::Ordering;

/// A number in a description: a bound of `plausible`, or `not_available`.
///
/// An integer is never turned into a float, so 64-bit integers stay exact. Exhaustive
/// on purpose, so that a caller handles both kinds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    /// An integer. `i128` holds every `u64` and every `i64`.
    Integer(i128),
    /// A floating-point number.
    Float(f64),
}

impl Number {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a scaled value is exact to 53 bits (ADR 0011)"
    )]
    pub(crate) fn to_f64(self) -> f64 {
        match self {
            Self::Integer(integer) => integer as f64,
            Self::Float(float) => float,
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "the nearest f32 is wanted; a number too large for one becomes infinite"
    )]
    pub(crate) fn to_f32(self) -> f32 {
        match self {
            Self::Integer(integer) => integer as f32,
            Self::Float(float) => float as f32,
        }
    }

    /// Compares exactly, without turning an integer into a float.
    pub(crate) fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => Some(a.cmp(&b)),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(&b),
            (Self::Integer(a), Self::Float(b)) => compare_with_float(a, b),
            (Self::Float(a), Self::Integer(b)) => compare_with_float(b, a).map(Ordering::reverse),
        }
    }
}

fn compare_with_float(integer: i128, float: f64) -> Option<Ordering> {
    let (whole, fraction) = split(float);
    let rest = 0.0.partial_cmp(&fraction)?;
    Some(integer.cmp(&whole).then(rest))
}

/// Rounds to the nearest integer, halves away from zero. A result too large for
/// `i128` becomes its nearest limit, which no register can hold.
pub(crate) fn round(float: f64) -> i128 {
    let (whole, fraction) = split(float);
    if fraction >= 0.5 {
        whole.saturating_add(1)
    } else if fraction <= -0.5 {
        whole.saturating_sub(1)
    } else {
        whole
    }
}

/// The whole part, and the fraction with the same sign. Both are exact up to the
/// limits of `i128`. `core` has no `f64::trunc` or `f64::round` yet.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the cast to i128 drops the fraction on purpose, and what is left is a whole f64"
)]
fn split(float: f64) -> (i128, f64) {
    let whole = float as i128;
    (whole, float - whole as f64)
}

#[cfg(feature = "serde")]
mod saved {
    use super::Number;
    use serde::de::{Deserialize, Deserializer, Visitor};
    use serde::ser::{Error, Serialize, Serializer};

    impl Serialize for Number {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            match *self {
                Self::Float(float) => serializer.serialize_f64(float),
                Self::Integer(integer) => {
                    if let Ok(unsigned) = u64::try_from(integer) {
                        serializer.serialize_u64(unsigned)
                    } else if let Ok(signed) = i64::try_from(integer) {
                        serializer.serialize_i64(signed)
                    } else {
                        Err(S::Error::custom("integer over 64 bits"))
                    }
                }
            }
        }
    }

    struct NumberVisitor;

    impl Visitor<'_> for NumberVisitor {
        type Value = Number;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a number")
        }

        fn visit_u64<E>(self, integer: u64) -> Result<Number, E> {
            Ok(Number::Integer(integer.into()))
        }

        fn visit_i64<E>(self, integer: i64) -> Result<Number, E> {
            Ok(Number::Integer(integer.into()))
        }

        fn visit_f64<E>(self, float: f64) -> Result<Number, E> {
            Ok(Number::Float(float))
        }
    }

    impl<'de> Deserialize<'de> for Number {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            // An untagged enum would do this, but it needs an allocator.
            deserializer.deserialize_any(NumberVisitor)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_halves_away_from_zero() {
        for (float, rounded) in [
            (0.0, 0),
            (0.5, 1),
            (-0.5, -1),
            (1.5, 2),
            (2.5, 3),
            (-2.5, -3),
            (2.499_999_999_999_999_6, 2),
            // Adding 0.5 to this one before truncating would give 1.
            (0.499_999_999_999_999_94, 0),
            (4_503_599_627_370_495.5, 4_503_599_627_370_496),
            (-9_223_372_036_854_775_808.0, i128::from(i64::MIN)),
            (18_446_744_073_709_551_616.0, 1 << 64),
            (1e300, i128::MAX),
            (f64::NEG_INFINITY, i128::MIN),
        ] {
            assert_eq!(round(float), rounded, "{float}");
        }
    }

    #[test]
    fn compares_an_integer_with_a_float_exactly() {
        use Ordering::{Equal, Greater, Less};
        // 2^53 + 1 is not an f64: turned into one, it would equal 2^53.
        let odd = (1_i128 << 53) + 1;
        for (integer, float, expected) in [
            (odd, 9_007_199_254_740_992.0, Greater),
            (odd - 1, 9_007_199_254_740_992.0, Equal),
            (i128::from(u64::MAX), 18_446_744_073_709_551_616.0, Less),
            (i128::from(i64::MIN), -9_223_372_036_854_775_808.0, Equal),
            (2, 2.5, Less),
            (3, 2.5, Greater),
            (-2, -2.5, Greater),
            (-3, -2.5, Less),
            (0, -0.0, Equal),
            (7, 1e300, Less),
            (7, -1e300, Greater),
        ] {
            let (integer, float) = (Number::Integer(integer), Number::Float(float));
            assert_eq!(
                integer.compare(float),
                Some(expected),
                "{integer:?} {float:?}"
            );
            assert_eq!(float.compare(integer), Some(expected.reverse()));
        }
    }
}
