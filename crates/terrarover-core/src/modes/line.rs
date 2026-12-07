//! Line following with the three IR sensors.

use super::{DriveMode, ModeInput, ModeOutput, SensorSet};
use crate::command::ModeKind;
use crate::config::LineFollowingConfig;
use crate::ports::{LineReading, WheelSpeeds};
use crate::units::Timestamp;

/// Follows a dark line with the left/center/right IR sensors.
///
/// Strategy pattern: concrete [`DriveMode`]. Decision table:
///
/// | left | center | right | action |
/// |---|---|---|---|
/// | 0 | 1 | 0 | forward |
/// | 1 | 1 | 0 | turn left |
/// | 1 | 0 | 0 | sharp left (the line is further away) |
/// | 0 | 1 | 1 | turn right |
/// | 0 | 0 | 1 | sharp right |
/// | 1 | 1 | 1 | stop (crossing or end mark) |
/// | 0 | 0 | 0 or 1 | 0 | 1 | line lost: keep the last command for `line_lost_timeout`, then stop |
///
/// The Freenove code uses the sharper turn for "outer + center"; here the
/// sharper turn goes to "outer sensor alone", where the line is furthest from
/// the center.
#[derive(Debug, Clone, PartialEq)]
pub struct LineFollowingMode {
    config: LineFollowingConfig,
    last_output: WheelSpeeds,
    line_lost_since: Option<Timestamp>,
}

impl LineFollowingMode {
    /// Creates the mode with the given speeds and timeout.
    #[must_use]
    pub fn new(config: LineFollowingConfig) -> Self {
        Self {
            config,
            last_output: WheelSpeeds::STOPPED,
            line_lost_since: None,
        }
    }

    /// Wheel powers for a reading, or `None` if the line is lost.
    fn react(&self, reading: LineReading) -> Option<WheelSpeeds> {
        let c = &self.config;
        let wheels = match (reading.left, reading.center, reading.right) {
            (false, true, false) => WheelSpeeds::sides(c.forward_speed, c.forward_speed),
            (true, true, false) => WheelSpeeds::sides(c.turn_inner, c.turn_outer),
            (true, false, false) => WheelSpeeds::sides(c.sharp_inner, c.sharp_outer),
            (false, true, true) => WheelSpeeds::sides(c.turn_outer, c.turn_inner),
            (false, false, true) => WheelSpeeds::sides(c.sharp_outer, c.sharp_inner),
            (true, true, true) => WheelSpeeds::STOPPED,
            (false, false, false) | (true, false, true) => return None,
        };
        Some(wheels)
    }
}

impl DriveMode for LineFollowingMode {
    fn kind(&self) -> ModeKind {
        ModeKind::LineFollowing
    }

    fn required_sensors(&self) -> SensorSet {
        SensorSet {
            line: true,
            ..SensorSet::NONE
        }
    }

    fn on_enter(&mut self, _now: Timestamp) {
        self.last_output = WheelSpeeds::STOPPED;
        self.line_lost_since = None;
    }

    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput {
        // No reading this tick (sensor error): stop rather than guess; the
        // facade halts after repeated errors.
        let Some(reading) = input.sensors.line else {
            return ModeOutput::default();
        };
        let wheels = match self.react(reading) {
            Some(wheels) => {
                self.line_lost_since = None;
                self.last_output = wheels;
                wheels
            }
            None => {
                let since = *self.line_lost_since.get_or_insert(input.now);
                // Keeping the last command briefly lets the rover cross small
                // gaps and recover from overshooting a bend.
                if input.now.saturating_since(since) > self.config.line_lost_timeout {
                    self.last_output = WheelSpeeds::STOPPED;
                }
                self.last_output
            }
        };
        ModeOutput { wheels, head: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::HeadPose;
    use crate::modes::SensorSnapshot;
    use std::time::Duration;

    fn step(mode: &mut LineFollowingMode, at_ms: u64, reading: Option<LineReading>) -> WheelSpeeds {
        let sensors = SensorSnapshot {
            line: reading,
            ..SensorSnapshot::default()
        };
        mode.step(&ModeInput {
            now: Timestamp::from_elapsed(Duration::from_millis(at_ms)),
            sensors: &sensors,
            head: HeadPose::CENTER,
            operator: None,
        })
        .wheels
    }

    #[test]
    fn decision_table() {
        let c = LineFollowingConfig::default();
        let mut mode = LineFollowingMode::new(c);
        let r = LineReading::new;
        assert_eq!(
            step(&mut mode, 0, Some(r(false, true, false))),
            WheelSpeeds::sides(c.forward_speed, c.forward_speed)
        );
        assert_eq!(
            step(&mut mode, 0, Some(r(true, true, false))),
            WheelSpeeds::sides(c.turn_inner, c.turn_outer)
        );
        assert_eq!(
            step(&mut mode, 0, Some(r(true, false, false))),
            WheelSpeeds::sides(c.sharp_inner, c.sharp_outer)
        );
        assert_eq!(
            step(&mut mode, 0, Some(r(false, true, true))),
            WheelSpeeds::sides(c.turn_outer, c.turn_inner)
        );
        assert_eq!(
            step(&mut mode, 0, Some(r(false, false, true))),
            WheelSpeeds::sides(c.sharp_outer, c.sharp_inner)
        );
        assert_eq!(
            step(&mut mode, 0, Some(r(true, true, true))),
            WheelSpeeds::STOPPED
        );
    }

    #[test]
    fn keeps_last_command_then_stops_when_line_lost() {
        let c = LineFollowingConfig::default();
        let mut mode = LineFollowingMode::new(c);
        let forward = step(&mut mode, 0, Some(LineReading::new(false, true, false)));
        let lost = Some(LineReading::default());
        assert_eq!(step(&mut mode, 50, lost), forward);
        assert_eq!(step(&mut mode, 550, lost), forward);
        assert_eq!(step(&mut mode, 600, lost), WheelSpeeds::STOPPED);
        // Finding the line again resumes immediately.
        assert_eq!(
            step(&mut mode, 650, Some(LineReading::new(false, true, false))),
            forward
        );
    }

    #[test]
    fn missing_reading_stops() {
        let mut mode = LineFollowingMode::new(LineFollowingConfig::default());
        step(&mut mode, 0, Some(LineReading::new(false, true, false)));
        assert_eq!(step(&mut mode, 50, None), WheelSpeeds::STOPPED);
    }
}
