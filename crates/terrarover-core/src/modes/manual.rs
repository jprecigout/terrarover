//! Manual driving: the operator's last drive command is applied as is.

use super::{DriveMode, ModeInput, ModeOutput, SensorSet};
use crate::command::ModeKind;
use crate::kinematics;
use crate::ports::WheelSpeeds;

/// Applies the latest operator [`DriveCommand`](crate::command::DriveCommand);
/// zero power if there is none.
///
/// Strategy pattern: concrete [`DriveMode`]. The command timeout is enforced
/// by the safety layer of the facade, not here, so that the rule is the same
/// whatever the source of the command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ManualMode;

impl ManualMode {
    /// Creates the mode.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl DriveMode for ManualMode {
    fn kind(&self) -> ModeKind {
        ModeKind::Manual
    }

    fn required_sensors(&self) -> SensorSet {
        SensorSet::NONE
    }

    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput {
        let wheels = input.operator.map_or(WheelSpeeds::STOPPED, |(command, _)| {
            kinematics::to_wheels(command)
        });
        ModeOutput { wheels, head: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{DriveCommand, HeadPose};
    use crate::modes::SensorSnapshot;
    use crate::units::{Speed, Timestamp};

    #[test]
    fn applies_operator_command_or_stops() {
        let sensors = SensorSnapshot::default();
        let mut mode = ManualMode::new();
        let mut input = ModeInput {
            now: Timestamp::default(),
            sensors: &sensors,
            head: HeadPose::CENTER,
            operator: None,
        };
        assert_eq!(mode.step(&input).wheels, WheelSpeeds::STOPPED);

        let half = Speed::from_ratio_saturating(0.5);
        input.operator = Some((
            DriveCommand::Arcade {
                throttle: half,
                turn: Speed::ZERO,
            },
            Timestamp::default(),
        ));
        assert_eq!(mode.step(&input).wheels, WheelSpeeds::sides(half, half));
    }
}
