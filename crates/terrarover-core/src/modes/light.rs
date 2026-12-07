//! Light following with the two photoresistors.

use super::{DriveMode, ModeInput, ModeOutput, SensorSet};
use crate::command::ModeKind;
use crate::config::LightFollowingConfig;
use crate::ports::WheelSpeeds;

/// Turns in place towards the brighter photoresistor; stops when both sides
/// differ by less than the dead band.
///
/// Strategy pattern: concrete [`DriveMode`]. A higher voltage means more
/// light (to be confirmed, `docs/materiel.md` § 5); thresholds are voltages
/// and therefore depend on the PCB version.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightFollowingMode {
    config: LightFollowingConfig,
}

impl LightFollowingMode {
    /// Creates the mode with the given turn power and dead band.
    #[must_use]
    pub const fn new(config: LightFollowingConfig) -> Self {
        Self { config }
    }
}

impl DriveMode for LightFollowingMode {
    fn kind(&self) -> ModeKind {
        ModeKind::LightFollowing
    }

    fn required_sensors(&self) -> SensorSet {
        SensorSet {
            light: true,
            ..SensorSet::NONE
        }
    }

    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput {
        let turn = self.config.turn_speed;
        let wheels = match input.sensors.light {
            // The dead band avoids oscillating around the light direction
            // because of sensor noise.
            Some(reading) if reading.left.abs_diff(reading.right) >= self.config.dead_band => {
                if reading.left > reading.right {
                    WheelSpeeds::sides(-turn, turn)
                } else {
                    WheelSpeeds::sides(turn, -turn)
                }
            }
            _ => WheelSpeeds::STOPPED,
        };
        ModeOutput { wheels, head: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::HeadPose;
    use crate::modes::SensorSnapshot;
    use crate::ports::LightReading;
    use crate::units::{Timestamp, Voltage};

    fn step(left_mv: u32, right_mv: u32) -> WheelSpeeds {
        let sensors = SensorSnapshot {
            light: Some(LightReading {
                left: Voltage::from_millivolts(left_mv),
                right: Voltage::from_millivolts(right_mv),
            }),
            ..SensorSnapshot::default()
        };
        LightFollowingMode::new(LightFollowingConfig::default())
            .step(&ModeInput {
                now: Timestamp::default(),
                sensors: &sensors,
                head: HeadPose::CENTER,
                operator: None,
            })
            .wheels
    }

    #[test]
    fn turns_towards_light_and_stops_in_dead_band() {
        let turn = LightFollowingConfig::default().turn_speed;
        assert_eq!(step(2000, 1000), WheelSpeeds::sides(-turn, turn));
        assert_eq!(step(1000, 2000), WheelSpeeds::sides(turn, -turn));
        assert_eq!(step(1500, 1600), WheelSpeeds::STOPPED);
    }
}
