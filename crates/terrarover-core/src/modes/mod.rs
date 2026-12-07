//! Driving modes.
//!
//! Strategy pattern (`docs/design-patterns.md` § 3): every mode implements
//! [`DriveMode`], a pure computation from a sensor snapshot to an actuator
//! intent. The [`Rover`](crate::rover::Rover) facade holds the active mode as
//! a `Box<dyn DriveMode>` and swaps it at run time.
//!
//! Simple Factory (`docs/design-patterns.md` § 3 bis): [`create`] turns a
//! [`ModeKind`] into a fresh, configured strategy, so the facade never names
//! the concrete mode types.

mod light;
mod line;
mod manual;
mod obstacle;

pub use light::LightFollowingMode;
pub use line::LineFollowingMode;
pub use manual::ManualMode;
pub use obstacle::ObstacleAvoidanceMode;

use crate::command::{DriveCommand, HeadPose, ModeKind};
use crate::config::ModesConfig;
use crate::ports::{LightReading, LineReading, WheelSpeeds};
use crate::units::{Distance, Timestamp};

/// Which sensors a mode needs on each step; the rover reads only those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SensorSet {
    /// Range finder.
    pub distance: bool,
    /// Line-tracking array.
    pub line: bool,
    /// Photoresistors.
    pub light: bool,
}

impl SensorSet {
    /// No sensor at all.
    pub const NONE: Self = Self {
        distance: false,
        line: false,
        light: false,
    };
}

/// Sensor values read during the current tick (`None` = not requested or read failed).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SensorSnapshot {
    /// Range finder result; `Some(None)` means "measured, no echo".
    pub distance: Option<Option<Distance>>,
    /// Line-tracking result.
    pub line: Option<LineReading>,
    /// Photoresistor result.
    pub light: Option<LightReading>,
}

/// Everything a mode may look at to decide; it never touches ports directly.
#[derive(Debug, Clone, Copy)]
pub struct ModeInput<'a> {
    /// Current time.
    pub now: Timestamp,
    /// Sensors read this tick.
    pub sensors: &'a SensorSnapshot,
    /// Last commanded head pose.
    pub head: HeadPose,
    /// Latest operator drive command with its reception time (manual mode).
    pub operator: Option<(DriveCommand, Timestamp)>,
}

/// Actuator intent produced by a mode, before the safety governor.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModeOutput {
    /// Requested wheel powers.
    pub wheels: WheelSpeeds,
    /// Requested head pose; `None` keeps the current pose.
    pub head: Option<HeadPose>,
}

/// Driving behaviour (Strategy pattern). Implementations are pure computations:
/// no I/O, no sleeping, time comes from [`ModeInput::now`].
pub trait DriveMode: Send {
    /// Identifies the mode.
    fn kind(&self) -> ModeKind;

    /// Sensors to read before each [`DriveMode::step`].
    fn required_sensors(&self) -> SensorSet;

    /// Whether this mode drives the head (operator `PointHead` commands are then rejected).
    fn controls_head(&self) -> bool {
        false
    }

    /// Called once when the mode becomes active, to reset internal timers.
    fn on_enter(&mut self, now: Timestamp) {
        let _ = now;
    }

    /// Computes the next actuator intent.
    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput;
}

/// Creates a fresh strategy for `kind`, configured from `config`
/// (Simple Factory pattern).
///
/// A new instance is built on every activation so that no state (scan phase,
/// line-lost timer) leaks from one activation to the next.
#[must_use]
pub fn create(kind: ModeKind, config: &ModesConfig) -> Box<dyn DriveMode> {
    // `ModeKind` is `#[non_exhaustive]` only for downstream crates: inside this
    // crate the match stays exhaustive, so adding a mode without a branch
    // here does not compile.
    match kind {
        ModeKind::Manual => Box::new(ManualMode::new()),
        ModeKind::ObstacleAvoidance => Box::new(ObstacleAvoidanceMode::new(config.obstacle)),
        ModeKind::LineFollowing => Box::new(LineFollowingMode::new(config.line)),
        ModeKind::LightFollowing => Box::new(LightFollowingMode::new(config.light)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_builds_the_requested_kind() {
        let config = ModesConfig::default();
        for kind in [
            ModeKind::Manual,
            ModeKind::ObstacleAvoidance,
            ModeKind::LineFollowing,
            ModeKind::LightFollowing,
        ] {
            assert_eq!(create(kind, &config).kind(), kind);
        }
    }

    #[test]
    fn only_obstacle_avoidance_owns_the_head() {
        let config = ModesConfig::default();
        assert!(create(ModeKind::ObstacleAvoidance, &config).controls_head());
        assert!(!create(ModeKind::Manual, &config).controls_head());
        assert!(!create(ModeKind::LineFollowing, &config).controls_head());
        assert!(!create(ModeKind::LightFollowing, &config).controls_head());
    }

    #[test]
    fn sensor_requirements() {
        let config = ModesConfig::default();
        assert_eq!(
            create(ModeKind::Manual, &config).required_sensors(),
            SensorSet::NONE
        );
        assert!(
            create(ModeKind::ObstacleAvoidance, &config)
                .required_sensors()
                .distance
        );
        assert!(
            create(ModeKind::LineFollowing, &config)
                .required_sensors()
                .line
        );
        assert!(
            create(ModeKind::LightFollowing, &config)
                .required_sensors()
                .light
        );
    }
}
