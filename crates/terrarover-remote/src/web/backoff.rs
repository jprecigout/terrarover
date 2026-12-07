//! Growing wait imposed on an address after a failed authentication
//! (ADR 0015 § 3).
//!
//! The 256-bit pre-shared key makes guessing hopeless; the wait protects the
//! CPU of the Zero 2 W from a flood of Noise handshakes. Delays: 1 s after the
//! first failure, doubled up to 30 s. A successful session clears the entry.
//! IPv6 addresses count per /64 prefix: one host usually owns a whole /64
//! and could otherwise rotate addresses to escape the wait.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use terrarover_core::units::Timestamp;

/// First wait after a failure.
const FIRST_DELAY: Duration = Duration::from_secs(1);

/// Longest wait.
const MAX_DELAY: Duration = Duration::from_secs(30);

/// Largest number of addresses remembered (bounded memory).
const MAX_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    until: Timestamp,
}

/// Failed authentications per address.
#[derive(Debug, Default)]
pub(crate) struct Backoff {
    entries: HashMap<IpAddr, Entry>,
}

/// Key of an address: itself for IPv4, its /64 prefix for IPv6.
fn key(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => {
            let prefix = u128::from(v6) & !u128::from(u64::MAX);
            IpAddr::V6(Ipv6Addr::from(prefix))
        }
    }
}

impl Backoff {
    /// Whether `address` must still wait at `now`.
    pub(crate) fn is_blocked(&self, address: IpAddr, now: Timestamp) -> bool {
        self.entries
            .get(&key(address))
            .is_some_and(|entry| now < entry.until)
    }

    /// Records a failure; returns the wait now imposed.
    pub(crate) fn record_failure(&mut self, address: IpAddr, now: Timestamp) -> Duration {
        let address = key(address);
        if !self.entries.contains_key(&address) && self.entries.len() >= MAX_ENTRIES {
            self.make_room(now);
        }
        let failures = self
            .entries
            .get(&address)
            .map_or(1, |entry| entry.failures.saturating_add(1));
        // 1 s × 2^(failures − 1), capped: the exponent is bounded before the
        // shift so that it cannot overflow.
        let exponent = (failures - 1).min(5);
        let delay = (FIRST_DELAY * (1_u32 << exponent)).min(MAX_DELAY);
        self.entries.insert(
            address,
            Entry {
                failures,
                until: now.saturating_add(delay),
            },
        );
        delay
    }

    /// Forgets the failures of `address` (authenticated session).
    pub(crate) fn record_success(&mut self, address: IpAddr) {
        self.entries.remove(&key(address));
    }

    /// Drops expired entries, or the one expiring first if none is expired.
    fn make_room(&mut self, now: Timestamp) {
        self.entries.retain(|_, entry| now < entry.until);
        if self.entries.len() >= MAX_ENTRIES {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.until)
                .map(|(address, _)| *address)
            {
                self.entries.remove(&oldest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn at(secs: u64) -> Timestamp {
        Timestamp::from_elapsed(Duration::from_secs(secs))
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
    }

    #[test]
    fn delay_doubles_up_to_thirty_seconds() {
        let mut backoff = Backoff::default();
        let delays: Vec<_> = (0..8)
            .map(|_| backoff.record_failure(ip(1), at(0)).as_secs())
            .collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn blocked_until_the_delay_then_cleared_by_success() {
        let mut backoff = Backoff::default();
        backoff.record_failure(ip(1), at(10));
        assert!(backoff.is_blocked(ip(1), at(10)));
        assert!(!backoff.is_blocked(ip(2), at(10)));
        assert!(!backoff.is_blocked(ip(1), at(11)));
        backoff.record_failure(ip(1), at(11));
        backoff.record_success(ip(1));
        assert!(!backoff.is_blocked(ip(1), at(11)));
    }

    #[test]
    fn ipv6_addresses_of_one_prefix_share_their_wait() {
        let mut backoff = Backoff::default();
        let first: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same_prefix: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let other_prefix: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        backoff.record_failure(first, at(0));
        assert!(backoff.is_blocked(same_prefix, at(0)));
        assert!(!backoff.is_blocked(other_prefix, at(0)));
    }

    #[test]
    fn memory_stays_bounded() {
        let mut backoff = Backoff::default();
        for index in 0..1_000_u32 {
            let address = IpAddr::V4(Ipv4Addr::from(index));
            backoff.record_failure(address, at(0));
        }
        assert!(backoff.entries.len() <= MAX_ENTRIES);
    }
}
