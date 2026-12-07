//! Deterministic clock advanced by hand.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use terrarover_core::ports::Clock;
use terrarover_core::units::Timestamp;

/// [`Clock`] that only moves when the test says so.
///
/// Adapter pattern: implements the [`Clock`] port over a hand-driven counter
/// instead of the system monotonic clock.
///
/// Stored as nanoseconds in an atomic so it can be shared (`Arc`) between the
/// rover, the simulated world and the test without locking.
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicU64,
}

impl ManualClock {
    /// Creates a clock at the origin.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a clock at `start`.
    #[must_use]
    pub fn starting_at(start: Timestamp) -> Self {
        let clock = Self::new();
        clock.set(start);
        clock
    }

    /// Moves the clock forward by `delta` (saturating at `u64::MAX` nanoseconds, ~584 years).
    pub fn advance(&self, delta: Duration) {
        let delta = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        // `fetch_update` with a closure that always returns `Some` cannot fail.
        let _ = self
            .nanos
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                Some(n.saturating_add(delta))
            });
    }

    /// Sets the clock to `at`. Going backwards is allowed but breaks the
    /// monotonic contract of [`Clock`]: only use it before the test starts.
    pub fn set(&self, at: Timestamp) {
        let nanos = u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.nanos.store(nanos, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_elapsed(Duration::from_nanos(self.nanos.load(Ordering::SeqCst)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advances_only_on_demand() {
        let clock = ManualClock::starting_at(Timestamp::from_elapsed(Duration::from_secs(1)));
        assert_eq!(clock.now().elapsed(), Duration::from_secs(1));
        clock.advance(Duration::from_millis(50));
        assert_eq!(clock.now().elapsed(), Duration::from_millis(1050));
        clock.advance(Duration::MAX);
        assert_eq!(clock.now().elapsed(), Duration::from_nanos(u64::MAX));
    }
}
