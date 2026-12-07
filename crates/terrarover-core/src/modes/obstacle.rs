//! Obstacle avoidance with a scanning range finder.
//!
//! The range finder sits on the pan servo. The mode sweeps the head through
//! center, left, center, right; at each position it waits for the servo to
//! settle, takes one measurement and remembers it. The decision table is the
//! Freenove one (`Ultrasonic.run_motor`), with thresholds in configuration.
//!
//! Measurement age: each direction is refreshed once per sweep (four settle
//! periods, ~0.8–1 s with the defaults), so while the rover turns in place
//! the side values describe a direction it no longer faces. This is accepted
//! (Freenove does the same) but bounded: a measurement older than
//! `max_measurement_age` (two sweeps, at least 1 s) is treated as unknown and
//! the rover stops until that direction is measured again.

use std::time::Duration;

use super::{DriveMode, ModeInput, ModeOutput, SensorSet};
use crate::command::{HeadPose, ModeKind};
use crate::config::ObstacleAvoidanceConfig;
use crate::ports::WheelSpeeds;
use crate::units::{Angle, Distance, Timestamp};

/// Scan slot of a measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Left = 0,
    Center = 1,
    Right = 2,
}

/// Head sweep order. The center is measured twice per sweep because it
/// matters most for a rover moving forward.
const SWEEP: [Slot; 4] = [Slot::Center, Slot::Left, Slot::Center, Slot::Right];

/// One remembered measurement: `None` = no echo within range (way clear).
type Measurement = Option<Distance>;

/// Oldest measurement still used by the decision: two full sweeps, and at
/// least one second so that a zero settle time does not make every
/// measurement but the latest one stale.
///
/// `checked_mul` avoids the panic of `Duration * u32` on overflow: an absurd
/// configured settle time saturates to `Duration::MAX` (nothing goes stale).
fn max_measurement_age(config: &ObstacleAvoidanceConfig) -> Duration {
    config
        .settle_time
        .checked_mul(2 * SWEEP.len() as u32)
        .unwrap_or(Duration::MAX)
        .max(Duration::from_secs(1))
}

/// Cruises and steers away from obstacles using the scanning range finder.
///
/// Strategy pattern: concrete [`DriveMode`]; owns the head while active.
/// Without a valid measurement at all three positions, the rover stops.
#[derive(Debug, Clone, PartialEq)]
pub struct ObstacleAvoidanceMode {
    config: ObstacleAvoidanceConfig,
    sweep_index: usize,
    position_since: Option<Timestamp>,
    /// Last measurement of each slot with its time, used to bound its age.
    measurements: [Option<(Measurement, Timestamp)>; 3],
}

impl ObstacleAvoidanceMode {
    /// Creates the mode with the given thresholds and speeds.
    #[must_use]
    pub fn new(config: ObstacleAvoidanceConfig) -> Self {
        Self {
            config,
            sweep_index: 0,
            position_since: None,
            measurements: [None; 3],
        }
    }

    /// Head pose of a scan slot.
    fn pose(&self, slot: Slot) -> HeadPose {
        let pan = match slot {
            Slot::Left => self.config.scan_angle,
            Slot::Center => Angle::CENTER,
            // Negating a finite angle is always finite.
            Slot::Right => Angle::new_unchecked(-self.config.scan_angle.degrees()),
        };
        HeadPose {
            pan,
            tilt: Angle::CENTER,
        }
    }

    /// Freenove decision table on the three remembered measurements.
    fn decide(&self, now: Timestamp) -> WheelSpeeds {
        let max_age = max_measurement_age(&self.config);
        let fresh = |slot: Slot| {
            self.measurements[slot as usize]
                .filter(|(_, at)| now.saturating_since(*at) <= max_age)
                .map(|(measurement, _)| measurement)
        };
        let (Some(left), Some(center), Some(right)) =
            (fresh(Slot::Left), fresh(Slot::Center), fresh(Slot::Right))
        else {
            // A direction is unknown, too old, or its read failed: stop.
            return WheelSpeeds::STOPPED;
        };
        // A missing echo means nothing within range, i.e. "far".
        let closer_than = |m: Measurement, limit: Distance| m.is_some_and(|d| d < limit);
        let room = |m: Measurement| m.unwrap_or(Distance::from_mm(u32::MAX));
        let c = &self.config;
        let turn = c.turn_speed;
        let turn_left = WheelSpeeds::sides(-turn, turn);
        let turn_right = WheelSpeeds::sides(turn, -turn);

        if closer_than(center, c.reverse_distance) {
            WheelSpeeds::sides(-c.reverse_speed, -c.reverse_speed)
        } else if closer_than(center, c.avoid_distance) {
            if room(left) >= room(right) {
                turn_left
            } else {
                turn_right
            }
        } else if closer_than(left, c.side_distance) {
            turn_right
        } else if closer_than(right, c.side_distance) {
            turn_left
        } else {
            WheelSpeeds::sides(c.cruise_speed, c.cruise_speed)
        }
    }
}

impl DriveMode for ObstacleAvoidanceMode {
    fn kind(&self) -> ModeKind {
        ModeKind::ObstacleAvoidance
    }

    fn required_sensors(&self) -> SensorSet {
        SensorSet {
            distance: true,
            ..SensorSet::NONE
        }
    }

    fn controls_head(&self) -> bool {
        true
    }

    fn on_enter(&mut self, now: Timestamp) {
        self.sweep_index = 0;
        self.position_since = Some(now);
        self.measurements = [None; 3];
    }

    fn step(&mut self, input: &ModeInput<'_>) -> ModeOutput {
        let since = *self.position_since.get_or_insert(input.now);
        let slot = SWEEP[self.sweep_index];
        let settled = input.now.saturating_since(since) >= self.config.settle_time;

        // The snapshot was measured at the beginning of this tick, i.e. with
        // the head at the pose ordered by a previous step: it belongs to the
        // current slot only once the settle time has elapsed.
        if settled {
            match input.sensors.distance {
                Some(measurement) => {
                    self.measurements[slot as usize] = Some((measurement, input.now));
                    self.sweep_index = (self.sweep_index + 1) % SWEEP.len();
                    self.position_since = Some(input.now);
                }
                // Read failure: forget this direction so the rover stops
                // until it is measured again.
                None => self.measurements[slot as usize] = None,
            }
        }

        ModeOutput {
            wheels: self.decide(input.now),
            head: Some(self.pose(SWEEP[self.sweep_index])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::SensorSnapshot;
    use crate::units::Speed;

    fn ms(v: u64) -> Timestamp {
        Timestamp::from_elapsed(Duration::from_millis(v))
    }

    /// Runs the mode with a distance function of the head pan angle, one step
    /// every 50 ms, and returns the last output.
    fn run(mode: &mut ObstacleAvoidanceMode, cm_at: impl Fn(f32) -> Option<u32>) -> ModeOutput {
        mode.on_enter(ms(0));
        let mut head = HeadPose::CENTER;
        let mut out = ModeOutput::default();
        for i in 1..=40 {
            let sensors = SensorSnapshot {
                distance: Some(cm_at(head.pan.degrees()).map(Distance::from_cm)),
                ..SensorSnapshot::default()
            };
            out = mode.step(&ModeInput {
                now: ms(i * 50),
                sensors: &sensors,
                head,
                operator: None,
            });
            head = out.head.unwrap();
        }
        out
    }

    #[test]
    fn stops_until_every_direction_is_known() {
        let mut mode = ObstacleAvoidanceMode::new(ObstacleAvoidanceConfig::default());
        mode.on_enter(ms(0));
        let sensors = SensorSnapshot {
            distance: Some(Some(Distance::from_cm(100))),
            ..SensorSnapshot::default()
        };
        let out = mode.step(&ModeInput {
            now: ms(250),
            sensors: &sensors,
            head: HeadPose::CENTER,
            operator: None,
        });
        assert_eq!(out.wheels, WheelSpeeds::STOPPED);
        // Center measured, head moves on to the left position.
        assert_eq!(out.head.unwrap().pan.degrees(), 60.0);
    }

    #[test]
    fn cruises_when_clear() {
        let config = ObstacleAvoidanceConfig::default();
        let mut mode = ObstacleAvoidanceMode::new(config);
        let out = run(&mut mode, |_| None);
        assert_eq!(
            out.wheels,
            WheelSpeeds::sides(config.cruise_speed, config.cruise_speed)
        );
    }

    #[test]
    fn turns_towards_the_clearer_side_when_blocked_ahead() {
        let config = ObstacleAvoidanceConfig::default();
        let mut mode = ObstacleAvoidanceMode::new(config);
        // Wall 25 cm ahead, open on the right (negative pan), closer on the left.
        let out = run(&mut mode, |pan| {
            if pan > 1.0 {
                Some(40)
            } else if pan < -1.0 {
                None
            } else {
                Some(25)
            }
        });
        let t = config.turn_speed;
        assert_eq!(out.wheels, WheelSpeeds::sides(t, -t));
    }

    #[test]
    fn backs_away_from_a_very_close_obstacle() {
        let config = ObstacleAvoidanceConfig::default();
        let mut mode = ObstacleAvoidanceMode::new(config);
        let out = run(&mut mode, |_| Some(5));
        assert!(out.wheels.front_left < Speed::ZERO);
        assert!(out.wheels.front_right < Speed::ZERO);
    }

    #[test]
    fn veers_away_from_a_side_obstacle() {
        let config = ObstacleAvoidanceConfig::default();
        let mut mode = ObstacleAvoidanceMode::new(config);
        let out = run(&mut mode, |pan| if pan > 1.0 { Some(15) } else { None });
        let t = config.turn_speed;
        assert_eq!(out.wheels, WheelSpeeds::sides(t, -t));
    }

    #[test]
    fn stale_measurements_stop_the_rover() {
        let config = ObstacleAvoidanceConfig::default();
        assert_eq!(max_measurement_age(&config), Duration::from_millis(1600));
        let mut mode = ObstacleAvoidanceMode::new(config);
        let _ = run(&mut mode, |_| None);
        // Next step long after the last sweep: only the current slot is fresh.
        let sensors = SensorSnapshot {
            distance: Some(None),
            ..SensorSnapshot::default()
        };
        let too_old = max_measurement_age(&config) + Duration::from_millis(1);
        let late = ms(2000).saturating_add(too_old);
        let out = mode.step(&ModeInput {
            now: late,
            sensors: &sensors,
            head: HeadPose::CENTER,
            operator: None,
        });
        assert_eq!(out.wheels, WheelSpeeds::STOPPED);
    }

    #[test]
    fn read_failure_stops_the_rover() {
        let mut mode = ObstacleAvoidanceMode::new(ObstacleAvoidanceConfig::default());
        let _ = run(&mut mode, |_| None);
        let failed = SensorSnapshot::default();
        let out = mode.step(&ModeInput {
            now: ms(10_000),
            sensors: &failed,
            head: HeadPose::CENTER,
            operator: None,
        });
        assert_eq!(out.wheels, WheelSpeeds::STOPPED);
    }
}
