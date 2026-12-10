//! Page clock.
//!
//! The browser gives a monotonic time in milliseconds as a float
//! (`performance.now()`, origin = page load). The client logic works on whole
//! milliseconds; [`Millis`] keeps them apart from other integers.

use std::ops::Add;
use std::time::Duration;

/// Instant on the page clock, in whole milliseconds (Newtype pattern).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Millis(u64);

impl Millis {
    /// Origin of the clock.
    pub const ZERO: Self = Self(0);

    /// Wraps a number of milliseconds.
    #[must_use]
    pub const fn new(ms: u64) -> Self {
        Self(ms)
    }

    /// Converts a `performance.now()` value.
    ///
    /// The cast saturates: a negative value or NaN gives 0 and an infinite
    /// one `u64::MAX`, so that a broken clock cannot panic. Sub-millisecond
    /// precision is dropped (every delay of the protocol is in milliseconds).
    #[must_use]
    pub fn from_js(ms: f64) -> Self {
        // `as` from float to integer saturates and maps NaN to 0 (defined
        // behaviour since Rust 1.45), which is exactly what is wanted here.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "saturating float-to-int cast is the intended behaviour"
        )]
        Self(ms as u64)
    }

    /// Raw milliseconds.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Low 32 bits, as carried by `Ping { client_ms }`. The rover echoes it
    /// back and the round-trip time is a wrapping difference, so losing the
    /// high bits (every 49 days) is harmless.
    #[must_use]
    pub const fn wrapping_u32(self) -> u32 {
        // Truncation is the point: see above.
        #[expect(clippy::cast_possible_truncation, reason = "wrapping 32-bit timestamp")]
        let low = self.0 as u32;
        low
    }

    /// Time elapsed since `earlier` (zero if `earlier` is later: the clock
    /// is monotonic, but callers may pass stale values).
    #[must_use]
    pub fn since(self, earlier: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(earlier.0))
    }
}

impl Add<Duration> for Millis {
    type Output = Self;

    /// Adds a delay, saturating at the end of time.
    fn add(self, delay: Duration) -> Self {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_times_are_converted_safely() {
        assert_eq!(Millis::from_js(1234.9), Millis::new(1234));
        assert_eq!(Millis::from_js(-5.0), Millis::ZERO);
        assert_eq!(Millis::from_js(f64::NAN), Millis::ZERO);
        assert_eq!(Millis::from_js(f64::INFINITY).get(), u64::MAX);
    }

    #[test]
    fn arithmetic_saturates() {
        assert_eq!(Millis::new(5).since(Millis::new(9)), Duration::ZERO);
        assert_eq!(
            Millis::new(9).since(Millis::new(5)),
            Duration::from_millis(4)
        );
        assert_eq!(
            Millis::new(u64::MAX) + Duration::from_secs(1),
            Millis::new(u64::MAX)
        );
        assert_eq!(Millis::new(0x1_0000_0007).wrapping_u32(), 7);
    }
}
