//! Heartbeat and link watchdog of an open session (ADR 0015 § 5).
//!
//! The rover closes a session after `link_timeout` without a valid frame, so
//! the client sends `Ping` every `ping_period`. Symmetrically, the client
//! declares the link lost when the rover has said nothing for
//! `link_timeout`: it answers every `Ping` with a `Pong`, so silence means a
//! dead link (Wi-Fi cut, rover gone), not an idle one.

use std::time::Duration;

use terrarover_trp::wire::Timing;

use crate::time::Millis;

/// Shortest ping period honoured, whatever the rover announces: a zero
/// period would make the page ping on every poll.
const MIN_PING_PERIOD: Duration = Duration::from_millis(20);

/// How long the opening (handshake, `Hello`, `Welcome`) may take before the
/// client gives up. The rover allows 2 s by default (`trp.handshake_timeout`);
/// the margin covers a slow page load or radio.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// `Ping` schedule and link watchdog of one open session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heartbeat {
    period: Duration,
    timeout: Duration,
    next_ping: Millis,
    last_heard: Millis,
}

impl Heartbeat {
    /// Starts the schedule announced in `Welcome`, received at `now`: the
    /// first `Ping` is due one period later.
    #[must_use]
    pub fn new(timing: &Timing, now: Millis) -> Self {
        let period = Duration::from_millis(timing.ping_period_ms.into()).max(MIN_PING_PERIOD);
        Self {
            period,
            timeout: Duration::from_millis(timing.link_timeout_ms.into()),
            next_ping: now + period,
            last_heard: now,
        }
    }

    /// A valid frame arrived from the rover at `now`.
    pub fn heard(&mut self, now: Millis) {
        self.last_heard = self.last_heard.max(now);
    }

    /// Whether a `Ping` is due at `now`; if so, schedules the next one.
    ///
    /// The next ping is one period after `now`, not after the missed due
    /// time: a page throttled in the background sends one ping when it
    /// wakes up, not a burst.
    pub fn ping_due(&mut self, now: Millis) -> bool {
        if now < self.next_ping {
            return false;
        }
        self.next_ping = now + self.period;
        true
    }

    /// Whether the rover has been silent for longer than the link timeout.
    #[must_use]
    pub fn expired(&self, now: Millis) -> bool {
        now.since(self.last_heard) > self.timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Millis {
        Millis::new(ms)
    }

    #[test]
    fn pings_every_period_without_bursts() {
        let mut beat = Heartbeat::new(&Timing::default(), at(1_000));
        assert!(!beat.ping_due(at(1_199)));
        assert!(beat.ping_due(at(1_200)));
        assert!(!beat.ping_due(at(1_399)));
        // Woken up late: one ping, then the period restarts from now.
        assert!(beat.ping_due(at(3_000)));
        assert!(!beat.ping_due(at(3_100)));
        assert!(beat.ping_due(at(3_200)));
    }

    #[test]
    fn link_expires_after_the_timeout_of_silence() {
        let mut beat = Heartbeat::new(&Timing::default(), at(0));
        assert!(!beat.expired(at(1_000)));
        assert!(beat.expired(at(1_001)));
        beat.heard(at(900));
        assert!(!beat.expired(at(1_900)));
        assert!(beat.expired(at(1_901)));
        // A stale time never moves the deadline back.
        beat.heard(at(10));
        assert!(beat.expired(at(1_901)));
    }

    #[test]
    fn zero_period_is_raised() {
        let timing = Timing {
            ping_period_ms: 0,
            ..Timing::default()
        };
        let mut beat = Heartbeat::new(&timing, at(0));
        assert!(!beat.ping_due(at(19)));
        assert!(beat.ping_due(at(20)));
    }
}
