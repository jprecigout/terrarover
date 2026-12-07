//! Behavioural configuration of the rover core.
//!
//! [`RoverConfig`] only holds behaviour (timings, thresholds, speeds); the
//! hardware description (pins, addresses) lives in `terrarover-hardware`
//! (ADR 0002). Every structure implements `Default` with the reference values
//! of `docs/architecture.md` § 12 and, behind the `serde` feature, can be
//! deserialized from the TOML file assembled by the binary.
//!
//! Speeds are normalized power ratios (ADR 0010); the Freenove defaults are
//! derived from its raw duty values as `duty / 4095`.

use std::time::Duration;

use crate::head::HeadLimits;
use crate::rover::RoverError;
use crate::units::{Angle, Distance, Speed, Voltage};

/// Complete behavioural configuration of the rover.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct RoverConfig {
    /// Control loop settings.
    pub control: ControlConfig,
    /// Safety rules.
    pub safety: SafetyConfig,
    /// Battery supervision.
    pub battery: BatteryConfig,
    /// Head software limits.
    pub head: HeadLimits,
    /// Parameters of the driving modes.
    pub modes: ModesConfig,
}

impl RoverConfig {
    /// Checks the cross-field consistency of the configuration.
    ///
    /// # Errors
    /// Returns [`RoverError::InvalidConfig`] naming the first inconsistent setting.
    pub fn validate(&self) -> Result<(), RoverError> {
        let check = |ok: bool, what: &'static str| {
            if ok {
                Ok(())
            } else {
                Err(RoverError::InvalidConfig(what))
            }
        };
        check(!self.control.period.is_zero(), "control.period must be > 0")?;
        check(
            self.safety.max_consecutive_sensor_errors > 0,
            "safety.max_consecutive_sensor_errors must be > 0",
        )?;
        check(!self.battery.period.is_zero(), "battery.period must be > 0")?;
        check(
            self.battery.critical < self.battery.warning,
            "battery.critical must be below battery.warning",
        )?;
        check(
            self.head.is_valid(),
            "head limits must satisfy min <= 0 <= max",
        )?;
        let obstacle = &self.modes.obstacle;
        check(
            obstacle.reverse_distance <= obstacle.side_distance
                && obstacle.side_distance <= obstacle.avoid_distance,
            "modes.obstacle distances must satisfy reverse <= side <= avoid",
        )?;
        Ok(())
    }
}

/// Control loop settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct ControlConfig {
    /// Nominal period of [`Rover::tick`](crate::rover::Rover::tick) (50 ms = 20 Hz).
    pub period: Duration,
    /// Minimum interval between two telemetry events.
    pub telemetry_period: Duration,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            period: Duration::from_millis(50),
            telemetry_period: Duration::from_millis(500),
        }
    }
}

/// Safety rules of `docs/architecture.md` § 9 (layers 1 and 2) and speed governor.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct SafetyConfig {
    /// In manual mode, maximum time without a fresh drive command before stopping.
    pub command_timeout: Duration,
    /// Maximum time without any operator message (when `require_heartbeat`).
    pub link_timeout: Duration,
    /// Whether the link timeout applies (the Freenove client sends no heartbeat).
    pub require_heartbeat: bool,
    /// Largest wheel power allowed.
    pub max_speed: Speed,
    /// Time to ramp a wheel from zero to full power (0.5 s ⇔ 2.0 full scale per second).
    pub full_scale_ramp: Duration,
    /// Consecutive failed sensor reads tolerated before `Halted(Fault)`.
    pub max_consecutive_sensor_errors: u32,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            command_timeout: Duration::from_millis(500),
            link_timeout: Duration::from_secs(2),
            require_heartbeat: false,
            max_speed: Speed::new_unchecked(0.8),
            full_scale_ramp: Duration::from_millis(500),
            max_consecutive_sensor_errors: 3,
        }
    }
}

/// Battery supervision thresholds (to be adjusted to the actual pack,
/// `docs/materiel.md` § 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct BatteryConfig {
    /// Interval between two battery readings.
    pub period: Duration,
    /// Filtered voltage under which a low-battery alert is emitted.
    pub warning: Voltage,
    /// Filtered voltage under which the rover halts (after the grace period).
    pub critical: Voltage,
    /// Margin above a threshold required to clear it.
    pub hysteresis: Voltage,
    /// Time the filtered voltage must stay under `critical` before halting.
    pub critical_grace: Duration,
}

impl Default for BatteryConfig {
    fn default() -> Self {
        Self {
            period: Duration::from_secs(1),
            warning: Voltage::from_millivolts(6800),
            critical: Voltage::from_millivolts(6400),
            hysteresis: Voltage::from_millivolts(200),
            critical_grace: Duration::from_secs(3),
        }
    }
}

/// Parameters of every driving mode, used by [`modes::create`](crate::modes::create).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct ModesConfig {
    /// Obstacle avoidance.
    pub obstacle: ObstacleAvoidanceConfig,
    /// Line following.
    pub line: LineFollowingConfig,
    /// Light following.
    pub light: LightFollowingConfig,
}

/// Obstacle-avoidance parameters (Freenove `Ultrasonic.run_motor`, normalized).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct ObstacleAvoidanceConfig {
    /// Pan angle of the side scan positions (left = `+scan_angle`, right = `-scan_angle`).
    pub scan_angle: Angle,
    /// Time left to the servo (and the echo) to settle at each scan position.
    pub settle_time: Duration,
    /// Forward power when the way is clear (Freenove 600 / 4095).
    pub cruise_speed: Speed,
    /// Power of in-place turns (Freenove 1450 / 4095).
    pub turn_speed: Speed,
    /// Power used to back away from a very close obstacle.
    pub reverse_speed: Speed,
    /// Obstacle ahead closer than this: turn towards the clearer side (30 cm).
    pub avoid_distance: Distance,
    /// Obstacle on one side closer than this: veer away from it (20 cm).
    pub side_distance: Distance,
    /// Obstacle ahead closer than this: back away (10 cm).
    pub reverse_distance: Distance,
}

impl Default for ObstacleAvoidanceConfig {
    fn default() -> Self {
        Self {
            scan_angle: Angle::new_unchecked(60.0),
            settle_time: Duration::from_millis(200),
            cruise_speed: Speed::new_unchecked(0.15),
            turn_speed: Speed::new_unchecked(0.35),
            reverse_speed: Speed::new_unchecked(0.35),
            avoid_distance: Distance::from_cm(30),
            side_distance: Distance::from_cm(20),
            reverse_distance: Distance::from_cm(10),
        }
    }
}

/// Line-following parameters (Freenove `Line_Tracking.run`, normalized).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct LineFollowingConfig {
    /// Power when only the center sensor sees the line (Freenove 800 / 4095).
    pub forward_speed: Speed,
    /// Inner-side power of the normal turn, used when an outer sensor **and**
    /// the center sensor see the line (Freenove −1500 / 4095).
    pub turn_inner: Speed,
    /// Outer-side power of the normal turn (Freenove 2500 / 4095).
    pub turn_outer: Speed,
    /// Inner-side power of the sharp turn, used when an outer sensor **alone**
    /// sees the line, i.e. the line is furthest from the center (Freenove −2000 / 4095).
    pub sharp_inner: Speed,
    /// Outer-side power of the sharp turn (Freenove 4000 / 4095). Values above
    /// `safety.max_speed` are scaled down by the speed governor together with
    /// the inner side, so the inner/outer ratio (curvature) is preserved.
    pub sharp_outer: Speed,
    /// How long the last command is kept once the line is lost, before stopping.
    pub line_lost_timeout: Duration,
}

impl Default for LineFollowingConfig {
    fn default() -> Self {
        Self {
            // Freenove duty values normalized by 4095.
            forward_speed: Speed::new_unchecked(0.2),
            turn_inner: Speed::new_unchecked(-0.37),
            turn_outer: Speed::new_unchecked(0.61),
            sharp_inner: Speed::new_unchecked(-0.49),
            sharp_outer: Speed::new_unchecked(0.98),
            line_lost_timeout: Duration::from_millis(500),
        }
    }
}

/// Light-following parameters. Voltages depend on the PCB version (ADC reference).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct LightFollowingConfig {
    /// Power of in-place turns towards the brighter side.
    pub turn_speed: Speed,
    /// Difference between the two sensors under which the rover stops (Freenove 0.15 V).
    pub dead_band: Voltage,
}

impl Default for LightFollowingConfig {
    fn default() -> Self {
        Self {
            turn_speed: Speed::new_unchecked(0.3),
            dead_band: Voltage::from_millivolts(150),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_is_valid() {
        RoverConfig::default().validate().unwrap();
    }

    #[test]
    fn inconsistent_battery_thresholds_are_rejected() {
        let mut config = RoverConfig::default();
        config.battery.critical = Voltage::from_millivolts(7000);
        assert!(matches!(
            config.validate(),
            Err(RoverError::InvalidConfig(_))
        ));
    }

    #[test]
    fn zero_period_is_rejected() {
        let mut config = RoverConfig::default();
        config.control.period = Duration::ZERO;
        assert!(config.validate().is_err());
    }
}
