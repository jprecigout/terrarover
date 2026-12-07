//! Inbound requests addressed to the rover.
//!
//! Command pattern (data flavour): every driving adapter (remote protocol,
//! signal handler, loop-watchdog supervisor, tests) produces a [`Command`]
//! that the [`Rover`](crate::rover::Rover) facade validates against its state.
//! See `docs/design-patterns.md` § 5.
//!
//! A command travels to the control thread inside a [`Request`], which may
//! carry a [`RequestId`]: the rover then reports the outcome of that very
//! request with [`RoverEvent::CommandOutcome`](crate::event::RoverEvent::CommandOutcome)
//! (ADR 0016). Identifiers come from one shared [`RequestIds`] allocator.

use core::num::NonZeroU64;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::ports::WheelSpeeds;
use crate::units::{Angle, Rgb, Speed};

/// Driving mode selectable by the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ModeKind {
    /// Operator drives directly.
    Manual,
    /// Cruise and steer away from obstacles using the range finder.
    ObstacleAvoidance,
    /// Follow a dark line with the IR sensors.
    LineFollowing,
    /// Steer towards the brighter side using the photoresistors.
    LightFollowing,
}

/// Body-level driving request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DriveCommand {
    /// Forward/backward power plus rotation power, mixed by
    /// [`kinematics::mix_arcade`](crate::kinematics::mix_arcade).
    Arcade {
        /// Forward (positive) or backward (negative) power.
        throttle: Speed,
        /// Counter-clockwise (positive) or clockwise (negative) rotation power.
        turn: Speed,
    },
    /// Direct per-wheel control (used by the Freenove protocol).
    Wheels(WheelSpeeds),
}

/// Pan/tilt orientation of the sensor head.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HeadPose {
    /// Horizontal angle (positive = left).
    pub pan: Angle,
    /// Vertical angle (positive = up).
    pub tilt: Angle,
}

impl HeadPose {
    /// Both servos at their mechanical center.
    pub const CENTER: Self = Self {
        pan: Angle::CENTER,
        tilt: Angle::CENTER,
    };
}

/// Request sent to the rover by any driving adapter (Command pattern).
///
/// Commands are plain data: they can be queued, sent across threads, logged
/// and replayed in tests.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// Drive. Switches to [`ModeKind::Manual`] when the rover is idle or in an
    /// autonomous mode: the operator always takes over.
    Drive(DriveCommand),
    /// Stop driving and return to idle.
    Stop,
    /// Switch to the given mode.
    SetMode(ModeKind),
    /// Orient the head (only honoured when the operator owns the head).
    PointHead(HeadPose),
    /// Turn the buzzer on or off (relayed to the indicator observer
    /// through [`RoverEvent::IndicatorRequested`](crate::event::RoverEvent::IndicatorRequested)).
    SetBuzzer(bool),
    /// Set every LED to one color (relayed like [`Command::SetBuzzer`]).
    SetLeds(Rgb),
    /// Proof of life from the operator; refreshes the link deadline.
    Heartbeat,
    /// The operator link was lost (emitted by the remote adapter).
    LinkLost,
    /// The loop watchdog cut the actuators (sent by the runtime supervisor on
    /// the regular command channel); leads to `Halted(LoopStalled)`.
    WatchdogTripped,
    /// Immediately halt everything until [`Command::Resume`].
    EmergencyStop,
    /// Leave the halted state if the halt cause has cleared.
    Resume,
    /// Bring the rover to a safe state and end the control loop.
    Shutdown,
}

/// Correlation identifier of a [`Request`] (Newtype pattern).
///
/// Only [`RequestIds::next`] creates one, so that two adapters sharing the
/// allocator never receive the same identifier (ADR 0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(NonZeroU64);

impl RequestId {
    /// Raw value, for logs and wire formats.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl From<RequestId> for u64 {
    fn from(id: RequestId) -> Self {
        id.get()
    }
}

impl core::fmt::Display for RequestId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// Allocator of unique [`RequestId`]s, shared by every adapter through an
/// `Arc` to be injected by the composition root with its first consumer
/// (step 5 of the ADR 0015 plan).
///
/// A lock-free counter: allocation never blocks a network thread.
#[derive(Debug, Default)]
pub struct RequestIds(AtomicU64);

impl RequestIds {
    /// Creates an allocator whose first identifier is 1.
    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Returns a fresh identifier, never returned before by this allocator.
    ///
    /// # Panics
    /// Never in practice: the 64-bit counter would have to wrap, which takes
    /// about 585 years at one billion requests per second (2^64 / 10^9 s).
    #[must_use]
    pub fn next(&self) -> RequestId {
        // `Relaxed` is enough: only uniqueness matters, not the ordering with
        // other memory operations.
        let value = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        // Invariant: `value` is 0 only after 2^64 allocations (see # Panics).
        RequestId(NonZeroU64::new(value).expect("request identifier counter wrapped"))
    }
}

/// A [`Command`] on its way to the control thread, with an optional
/// correlation identifier.
///
/// `id: None` means that nobody waits for the outcome (Freenove protocol,
/// loop-watchdog supervisor, signals, streamed drive orders).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Correlation identifier; when present, the rover publishes
    /// [`RoverEvent::CommandOutcome`](crate::event::RoverEvent::CommandOutcome).
    pub id: Option<RequestId>,
    /// The command itself.
    pub command: Command,
}

impl Request {
    /// A request whose outcome is reported under `id`.
    #[must_use]
    pub const fn correlated(id: RequestId, command: Command) -> Self {
        Self {
            id: Some(id),
            command,
        }
    }
}

impl From<Command> for Request {
    /// An anonymous request: no outcome event.
    fn from(command: Command) -> Self {
        Self { id: None, command }
    }
}

/// Why a command was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum CommandRejected {
    /// The command is not valid in the current state.
    #[error("command not allowed in the current state")]
    NotAllowedInState,
    /// The active mode currently owns the head.
    #[error("the head is controlled by the active mode")]
    HeadBusy,
    /// The halt cause is still present.
    #[error("the halt cause has not cleared")]
    HaltCauseActive,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_comparable_data() {
        let a = Command::Drive(DriveCommand::Arcade {
            throttle: Speed::FULL_FORWARD,
            turn: Speed::ZERO,
        });
        assert_eq!(a.clone(), a);
        assert_ne!(a, Command::Stop);
        assert_eq!(HeadPose::default(), HeadPose::CENTER);
    }

    #[test]
    fn request_ids_are_unique_and_start_at_one() {
        let ids = RequestIds::new();
        let first = ids.next();
        let second = ids.next();
        assert_eq!(first.get(), 1);
        assert_eq!(second.get(), 2);
        assert!(first < second);
        assert_eq!(u64::from(second), 2);
        assert_eq!(second.to_string(), "#2");
    }

    #[test]
    fn request_ids_are_unique_across_threads() {
        let ids = std::sync::Arc::new(RequestIds::default());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let ids = std::sync::Arc::clone(&ids);
                std::thread::spawn(move || (0..1_000).map(|_| ids.next()).collect::<Vec<_>>())
            })
            .collect();
        let mut all: Vec<_> = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 4_000);
    }

    #[test]
    fn requests_from_commands_are_anonymous() {
        let request = Request::from(Command::Stop);
        assert_eq!(request.id, None);
        assert_eq!(request.command, Command::Stop);
        let id = RequestIds::new().next();
        assert_eq!(Request::correlated(id, Command::Stop).id, Some(id));
    }

    #[test]
    fn rejection_messages_are_english() {
        assert_eq!(
            CommandRejected::HeadBusy.to_string(),
            "the head is controlled by the active mode"
        );
    }
}
