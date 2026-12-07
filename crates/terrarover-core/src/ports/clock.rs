//! Time source port and its `std`-based implementation.

use std::time::Instant;

use crate::units::Timestamp;

/// Monotonic time source. Injected so that every time-based rule is testable.
pub trait Clock: Send + Sync {
    /// Returns the current monotonic time.
    fn now(&self) -> Timestamp;
}

/// [`Clock`] backed by `std::time::Instant`; its origin is the creation time.
///
/// It touches no hardware, so it lives in the core and is used both on the
/// rover and by PC demos. Tests use `terrarover_sim::ManualClock` instead.
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    /// Creates a clock whose origin is "now".
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for MonotonicClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_elapsed(self.origin.elapsed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_clock_never_goes_backwards() {
        let clock = MonotonicClock::new();
        let a = clock.now();
        let b = clock.now();
        assert!(b >= a);
    }
}
