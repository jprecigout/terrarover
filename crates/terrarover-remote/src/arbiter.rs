//! Which remote protocol may drive the rover (ADR 0015 § 7).
//!
//! An authenticated TRP session **suspends** the Freenove protocol: its
//! clients are closed, new connections refused, and none of its commands
//! reaches the rover, until `remote.resume_delay` after the end of the TRP
//! session (so that a browser reconnecting after a Wi-Fi drop is not
//! overtaken by an unauthenticated Freenove client).
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> FreenoveOpen
//!     FreenoveOpen --> TrpActive : enter_trp
//!     TrpActive --> Resuming : TrpLease dropped
//!     Resuming --> TrpActive : enter_trp
//!     Resuming --> FreenoveOpen : resume_delay elapsed
//! ```
//!
//! Ordering guarantee: a Freenove server forwards each command through
//! [`RemoteArbiter::with_freenove`], **under the arbiter lock**, and the TRP
//! adapter takes its [`TrpLease`] before queuing its own `Stop` (with retry,
//! like `send_reliably`). Any Freenove command is therefore queued either
//! before that `Stop` (and overridden by it) or not at all.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use terrarover_core::ports::{Clock, MonotonicClock};
use terrarover_core::units::Timestamp;

/// Protocol allowed to drive, as seen from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Pilot {
    /// The Freenove protocol is open (no TRP session).
    Freenove,
    /// A TRP session is open; Freenove is suspended.
    Trp,
    /// The TRP session ended recently; Freenove stays suspended until the
    /// resume delay has elapsed.
    Resuming,
}

/// Internal state; `TrpActive` carries the number of the current lease,
/// `Resuming` its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    FreenoveOpen,
    TrpActive { lease: u64 },
    Resuming { until: Timestamp },
}

/// State and lease counter, under one lock.
#[derive(Debug)]
struct Inner {
    state: State,
    /// Number given to the last lease.
    last_lease: u64,
}

/// Arbitration between the Freenove and TRP adapters.
///
/// State pattern: a small state machine shared by the servers through an
/// `Arc` injected by the composition root; not an event bus (Mediator is
/// ruled out, `docs/design-patterns.md`). Logs are written after the lock is
/// released, so that a slow log output never delays the other server.
pub struct RemoteArbiter {
    inner: Mutex<Inner>,
    clock: Arc<dyn Clock>,
    resume_delay: Duration,
}

impl std::fmt::Debug for RemoteArbiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `try_lock`: formatting the arbiter from inside `with_freenove`
        // must not deadlock on the non-reentrant lock.
        let state = self.inner.try_lock().map(|inner| inner.state).ok();
        f.debug_struct("RemoteArbiter")
            .field("state", &state)
            .field("resume_delay", &self.resume_delay)
            .finish_non_exhaustive()
    }
}

impl Default for RemoteArbiter {
    /// Freenove always open: what a Freenove server uses when no arbiter is
    /// injected (no TRP adapter).
    fn default() -> Self {
        Self::new(Arc::new(MonotonicClock::new()), Duration::ZERO)
    }
}

impl RemoteArbiter {
    /// Creates an arbiter with Freenove open; `resume_delay` is how long
    /// Freenove stays suspended after a TRP session ends.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, resume_delay: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner {
                state: State::FreenoveOpen,
                last_lease: 0,
            }),
            clock,
            resume_delay,
        }
    }

    /// Current pilot (leaves `Resuming` once the delay has elapsed).
    #[must_use]
    pub fn pilot(&self) -> Pilot {
        let (inner, reopened) = self.refreshed();
        let pilot = match inner.state {
            State::FreenoveOpen => Pilot::Freenove,
            State::TrpActive { .. } => Pilot::Trp,
            State::Resuming { .. } => Pilot::Resuming,
        };
        drop(inner);
        log_reopened(reopened);
        pilot
    }

    /// Whether the Freenove protocol may currently serve clients.
    #[must_use]
    pub fn freenove_allowed(&self) -> bool {
        self.pilot() == Pilot::Freenove
    }

    /// Runs `forward` only if Freenove is allowed, while holding the arbiter
    /// lock, and returns its result; `None` when Freenove is suspended (the
    /// command must then be dropped).
    ///
    /// `forward` must not block (a `try_send` on the command queue) and must
    /// not call the arbiter again (the lock is not reentrant).
    #[must_use]
    pub fn with_freenove<R>(&self, forward: impl FnOnce() -> R) -> Option<R> {
        let (inner, reopened) = self.refreshed();
        let result = (inner.state == State::FreenoveOpen).then(forward);
        drop(inner);
        log_reopened(reopened);
        result
    }

    /// An authenticated TRP **control** session opens: Freenove is suspended
    /// until the returned lease is dropped (then for the resume delay).
    ///
    /// Only the control session takes a lease (the video session does not).
    /// A new lease supersedes the previous one (`takeover`): only dropping the
    /// **current** lease starts the resume delay, so an old session closed
    /// after its replacement opened cannot reopen Freenove. Right after this
    /// call, the caller must queue its own `Stop`, retried while the queue is
    /// full (ADR 0015 § 7, see the ordering guarantee above).
    #[must_use = "Freenove reopens as soon as the lease is dropped"]
    pub fn enter_trp(self: &Arc<Self>) -> TrpLease {
        let mut inner = self.lock();
        // Wrapping is unreachable (2^64 sessions); it would only make an old
        // lease look current, which keeps Freenove suspended (safe side).
        inner.last_lease = inner.last_lease.wrapping_add(1);
        let lease = inner.last_lease;
        let was_open = !matches!(inner.state, State::TrpActive { .. });
        inner.state = State::TrpActive { lease };
        drop(inner);
        if was_open {
            tracing::info!("TRP session open, Freenove protocol suspended");
        }
        TrpLease {
            arbiter: Arc::clone(self),
            number: lease,
        }
    }

    /// Lease `number` ended: if it is the current one, Freenove reopens after
    /// the resume delay.
    fn leave_trp(&self, number: u64) {
        let mut inner = self.lock();
        if inner.state != (State::TrpActive { lease: number }) {
            return;
        }
        let until = self.clock.now().saturating_add(self.resume_delay);
        inner.state = State::Resuming { until };
        drop(inner);
        tracing::info!(delay = ?self.resume_delay, "TRP session closed, Freenove resumes after the delay");
    }

    /// Locked state, with an elapsed `Resuming` turned back into
    /// `FreenoveOpen`; the flag tells the caller to log it once unlocked.
    fn refreshed(&self) -> (MutexGuard<'_, Inner>, bool) {
        let mut inner = self.lock();
        let mut reopened = false;
        if let State::Resuming { until } = inner.state {
            if self.clock.now() >= until {
                inner.state = State::FreenoveOpen;
                reopened = true;
            }
        }
        (inner, reopened)
    }

    /// Locks the state. A poisoned lock is recovered: every holder writes
    /// whole `Copy` values, so the content is consistent even if one panicked.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Logs the end of the resume delay (outside the lock).
fn log_reopened(reopened: bool) {
    if reopened {
        tracing::info!("Freenove protocol open again");
    }
}

/// Proof that a TRP control session drives the rover; dropping it (end of
/// the session, or a panic of its thread) starts the resume delay (RAII
/// pattern), so that Freenove can never stay suspended forever.
#[derive(Debug)]
pub struct TrpLease {
    arbiter: Arc<RemoteArbiter>,
    /// Number of this lease (see [`RemoteArbiter::enter_trp`]).
    number: u64,
}

impl Drop for TrpLease {
    fn drop(&mut self) {
        self.arbiter.leave_trp(self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Debug, Default)]
    struct HandClock(AtomicU64);

    impl HandClock {
        fn set_ms(&self, ms: u64) {
            self.0.store(ms, Ordering::SeqCst);
        }
    }

    impl Clock for HandClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_elapsed(Duration::from_millis(self.0.load(Ordering::SeqCst)))
        }
    }

    fn arbiter(delay_ms: u64) -> (Arc<RemoteArbiter>, Arc<HandClock>) {
        let clock = Arc::new(HandClock::default());
        let arbiter = Arc::new(RemoteArbiter::new(
            Arc::clone(&clock) as Arc<dyn Clock>,
            Duration::from_millis(delay_ms),
        ));
        (arbiter, clock)
    }

    #[test]
    fn trp_suspends_freenove_until_the_resume_delay() {
        let (arbiter, clock) = arbiter(30_000);
        assert_eq!(arbiter.pilot(), Pilot::Freenove);
        assert_eq!(arbiter.with_freenove(|| 1), Some(1));

        let lease = arbiter.enter_trp();
        assert_eq!(arbiter.pilot(), Pilot::Trp);
        assert_eq!(arbiter.with_freenove(|| 1), None);

        clock.set_ms(1_000);
        drop(lease);
        assert_eq!(arbiter.pilot(), Pilot::Resuming);
        clock.set_ms(30_999);
        assert!(!arbiter.freenove_allowed());
        clock.set_ms(31_000);
        assert!(arbiter.freenove_allowed());
        assert_eq!(arbiter.pilot(), Pilot::Freenove);
    }

    #[test]
    fn reconnection_during_the_delay_keeps_freenove_suspended() {
        let (arbiter, clock) = arbiter(30_000);
        drop(arbiter.enter_trp());
        clock.set_ms(10_000);
        let _lease = arbiter.enter_trp();
        clock.set_ms(60_000);
        assert_eq!(arbiter.pilot(), Pilot::Trp);
    }

    #[test]
    fn leave_without_session_changes_nothing() {
        let (arbiter, _) = arbiter(30_000);
        arbiter.leave_trp(1);
        assert_eq!(arbiter.pilot(), Pilot::Freenove);
    }

    #[test]
    fn old_lease_dropped_after_a_takeover_keeps_freenove_suspended() {
        let (arbiter, _) = arbiter(0);
        let old = arbiter.enter_trp();
        let new = arbiter.enter_trp();
        drop(old);
        assert_eq!(arbiter.pilot(), Pilot::Trp);
        drop(new);
        assert_eq!(arbiter.pilot(), Pilot::Freenove);
    }

    #[test]
    fn panicking_session_still_releases_freenove() {
        let (arbiter, _) = arbiter(0);
        let held = Arc::clone(&arbiter);
        let session = std::thread::spawn(move || {
            let _lease = held.enter_trp();
            panic!("session thread crashed");
        });
        assert!(session.join().is_err());
        assert!(arbiter.freenove_allowed());
    }

    #[test]
    fn debug_never_deadlocks_inside_with_freenove() {
        let (arbiter, _) = arbiter(0);
        let shown = arbiter.with_freenove(|| format!("{arbiter:?}")).unwrap();
        assert!(shown.contains("RemoteArbiter"));
    }

    #[test]
    fn zero_delay_reopens_at_once_and_default_is_open() {
        let (arbiter, _) = arbiter(0);
        drop(arbiter.enter_trp());
        assert!(arbiter.freenove_allowed());
        assert!(RemoteArbiter::default().freenove_allowed());
    }
}
