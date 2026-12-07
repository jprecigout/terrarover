//! Inbound requests addressed to the rover.
//!
//! Command pattern (data flavour): every driving adapter (remote protocol,
//! signal handler, loop-watchdog supervisor, tests) produces a [`Command`]
//! that the [`Rover`](crate::rover::Rover) facade validates against its state.
//! See `docs/design-patterns.md` § 5.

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
    fn rejection_messages_are_english() {
        assert_eq!(
            CommandRejected::HeadBusy.to_string(),
            "the head is controlled by the active mode"
        );
    }
}
