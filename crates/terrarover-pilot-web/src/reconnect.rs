//! What the page does when its control session ends (ADR 0015 § 5 and § 7,
//! notes 41 and 45).
//!
//! Two rules decide everything:
//!
//! - **Retry only a key that worked.** A session that never opened with
//!   this key (wrong key, untrusted certificate, rover unreachable: the
//!   rover closes without a word, so the page cannot tell them apart) sends
//!   the user back to the key entry. Retrying would only lengthen the
//!   rover's back-off after a failed handshake (§ 3).
//! - **Take over only one's own ghost.** After a lost link, the rover may
//!   still hold the old session for up to `link_timeout`: a reconnection
//!   within that window asks for a takeover to replace it. Later, any open
//!   session is somebody else's, and the page gets `Busy` like any newcomer:
//!   the user decides with « Prendre la main ». An orderly end (`Goodbye`,
//!   page hidden) leaves no ghost at all.
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> NeverOpened
//!     NeverOpened --> Piloted : opened
//!     NeverOpened --> [*] : lost → ask for the key
//!     Piloted --> GhostWindow : lost (session had opened)
//!     GhostWindow --> Piloted : opened (takeover)
//!     GhostWindow --> Piloted : window over, retry without takeover
//!     Piloted --> Piloted : Goodbye (no ghost, no retry)
//! ```

use std::time::Duration;

use serde::Serialize;

use crate::time::Millis;

/// First reconnection delay after a lost link.
pub const RETRY_MIN: Duration = Duration::from_secs(1);

/// Largest reconnection delay (the delay doubles after each failure).
pub const RETRY_MAX: Duration = Duration::from_secs(10);

/// Margin added to `link_timeout` for the ghost window: the rover notices the
/// silence on its own clock and poll period.
const GHOST_MARGIN: Duration = Duration::from_secs(1);

/// Why the control session ended, as the page sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ending {
    /// Closed by the page itself (page hidden, new key…).
    Local,
    /// The rover acknowledged an orderly end (`ClientRequest`).
    ClientRequest,
    /// Another device pilots (refused without takeover).
    Busy,
    /// Another device took over this session.
    Replaced,
    /// No common protocol version.
    UnsupportedVersion,
    /// The rover closed the session itself (`Goodbye`: link timeout,
    /// protocol error, shutdown): worth retrying, but no ghost is left.
    ClosedByRover,
    /// Anything else: lost link, client-side failure, socket closed. The
    /// rover may still hold the session.
    Lost,
}

impl Ending {
    /// Ending named by the page: a goodbye reason label (see
    /// `update::goodbye_label`), `"local"`, or anything else for a loss.
    #[must_use]
    pub fn from_label(label: &str) -> Self {
        match label {
            "local" => Self::Local,
            "client-request" => Self::ClientRequest,
            "busy" => Self::Busy,
            "replaced" => Self::Replaced,
            "unsupported-version" => Self::UnsupportedVersion,
            "link-timeout" | "protocol-error" | "shutdown" => Self::ClosedByRover,
            _ => Self::Lost,
        }
    }
}

/// What the page should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Next {
    /// Nothing: the end was wanted.
    Stay,
    /// Show the key entry: this key never opened a session.
    AskKey,
    /// Another device pilots: offer « Prendre la main ».
    Busy,
    /// Another device took over: offer to take it back.
    Replaced,
    /// Protocol versions differ: nothing to retry.
    Incompatible,
    /// Reconnect after this delay (milliseconds); ask
    /// [`ReconnectPolicy::takeover`] at that time.
    Retry {
        /// Delay before the attempt.
        delay_ms: u64,
    },
}

/// Reconnection policy of the control session (see the module
/// documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// A control session has opened with the current key.
    piloted: bool,
    /// Link timeout announced by the rover in the last `Welcome`.
    link_timeout: Duration,
    /// When an open session was lost (start of the ghost window).
    lost_at: Option<Millis>,
    /// Next reconnection delay.
    delay: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectPolicy {
    /// Policy for a new key: nothing piloted yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            piloted: false,
            link_timeout: Duration::from_secs(1),
            lost_at: None,
            delay: RETRY_MIN,
        }
    }

    /// A control session opened; `link_timeout` comes from its `Welcome`.
    pub const fn opened(&mut self, link_timeout: Duration) {
        self.piloted = true;
        self.link_timeout = link_timeout;
        self.lost_at = None;
        self.delay = RETRY_MIN;
    }

    /// The control session ended at `now`; `ever_open`: it had opened.
    pub fn ended(&mut self, ending: Ending, ever_open: bool, now: Millis) -> Next {
        match ending {
            Ending::Local | Ending::ClientRequest => {
                // An orderly end: the rover closed the session, no ghost.
                self.lost_at = None;
                Next::Stay
            }
            Ending::Busy => Next::Busy,
            Ending::Replaced => {
                // Our session is gone for good: replaced, not a ghost.
                self.lost_at = None;
                Next::Replaced
            }
            Ending::UnsupportedVersion => Next::Incompatible,
            Ending::ClosedByRover | Ending::Lost => {
                if ending == Ending::ClosedByRover {
                    // The rover said goodbye: its session is gone.
                    self.lost_at = None;
                } else if ever_open {
                    self.lost_at = Some(now);
                }
                if !self.piloted {
                    return Next::AskKey;
                }
                let delay = self.delay;
                self.delay = (self.delay * 2).min(RETRY_MAX);
                Next::Retry {
                    delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                }
            }
        }
    }

    /// Whether a connection made at `now` should ask for a takeover: only
    /// while the rover may still hold this page's lost session.
    #[must_use]
    pub fn takeover(&self, now: Millis) -> bool {
        self.lost_at
            .is_some_and(|lost| now.since(lost) <= self.link_timeout + GHOST_MARGIN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Millis {
        Millis::new(ms)
    }

    #[test]
    fn a_key_that_never_worked_is_not_retried() {
        let mut policy = ReconnectPolicy::new();
        assert_eq!(policy.ended(Ending::Lost, false, at(0)), Next::AskKey);
        assert!(!policy.takeover(at(0)));
    }

    #[test]
    fn a_lost_pilot_takes_over_its_ghost_then_backs_off() {
        let mut policy = ReconnectPolicy::new();
        policy.opened(Duration::from_secs(1));
        assert_eq!(
            policy.ended(Ending::Lost, true, at(10_000)),
            Next::Retry { delay_ms: 1_000 }
        );
        // First retry: the ghost may still be open on the rover.
        assert!(policy.takeover(at(11_000)));
        // The attempt fails too (no session opened): longer delay, same window.
        assert_eq!(
            policy.ended(Ending::Lost, false, at(11_500)),
            Next::Retry { delay_ms: 2_000 }
        );
        // Window over (1 s timeout + 1 s margin): no takeover any more.
        assert!(policy.takeover(at(12_000)));
        assert!(!policy.takeover(at(12_001)));
        for expected in [4_000, 8_000, 10_000, 10_000] {
            assert_eq!(
                policy.ended(Ending::Lost, false, at(20_000)),
                Next::Retry { delay_ms: expected }
            );
        }
        // Reopened: back to the first delay.
        policy.opened(Duration::from_secs(1));
        assert_eq!(
            policy.ended(Ending::Lost, true, at(30_000)),
            Next::Retry { delay_ms: 1_000 }
        );
    }

    #[test]
    fn an_orderly_end_leaves_no_ghost() {
        // Page hidden: Stop and Goodbye sent. Shown again later, while
        // another device pilots: no silent takeover.
        let mut policy = ReconnectPolicy::new();
        policy.opened(Duration::from_secs(1));
        assert_eq!(policy.ended(Ending::Local, true, at(0)), Next::Stay);
        assert!(!policy.takeover(at(100)));
        // Hidden during the ghost window of a lost link: the window holds.
        policy.opened(Duration::from_secs(1));
        let _ = policy.ended(Ending::Lost, true, at(1_000));
        assert!(policy.takeover(at(1_500)));
    }

    #[test]
    fn a_goodbye_of_the_rover_is_retried_without_takeover() {
        let mut policy = ReconnectPolicy::new();
        policy.opened(Duration::from_secs(1));
        assert_eq!(
            policy.ended(Ending::from_label("link-timeout"), true, at(0)),
            Next::Retry { delay_ms: 1_000 }
        );
        assert!(!policy.takeover(at(1_000)));
    }

    #[test]
    fn other_pilots_are_left_to_the_user() {
        let mut policy = ReconnectPolicy::new();
        assert_eq!(policy.ended(Ending::Busy, false, at(0)), Next::Busy);
        policy.opened(Duration::from_secs(1));
        assert_eq!(policy.ended(Ending::Replaced, true, at(0)), Next::Replaced);
        assert!(!policy.takeover(at(0)));
        assert_eq!(
            policy.ended(Ending::UnsupportedVersion, false, at(0)),
            Next::Incompatible
        );
    }

    #[test]
    fn labels_and_json() {
        assert_eq!(Ending::from_label("busy"), Ending::Busy);
        assert_eq!(Ending::from_label("link-lost"), Ending::Lost);
        assert_eq!(Ending::from_label("shutdown"), Ending::ClosedByRover);
        assert_eq!(Ending::from_label("failed"), Ending::Lost);
        assert_eq!(
            serde_json::to_string(&Next::Retry { delay_ms: 2_000 }).unwrap(),
            "{\"action\":\"retry\",\"delay_ms\":2000}"
        );
        assert_eq!(
            serde_json::to_string(&Next::AskKey).unwrap(),
            "{\"action\":\"ask-key\"}"
        );
    }
}
