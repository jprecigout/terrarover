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
    serde(default, deny_unknown_fields)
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
    serde(default, deny_unknown_fields)
)]
pub struct ControlConfig {
    /// Nominal period of [`Rover::tick`](crate::rover::Rover::tick) (50 ms = 20 Hz).
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
    pub period: Duration,
    /// Minimum interval between two telemetry events.
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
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
    serde(default, deny_unknown_fields)
)]
pub struct SafetyConfig {
    /// In manual mode, maximum time without a fresh drive command before stopping.
    ///
    /// Defaults to 5 s (user decision, ADR 0014): the Freenove client sends a
    /// single order when a key is pressed and nothing while it is held, so a
    /// shorter timeout would stop the rover under a held key.
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
    pub command_timeout: Duration,
    /// Maximum time without any operator message (when `require_heartbeat`).
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
    pub link_timeout: Duration,
    /// Whether the link timeout applies (the Freenove client sends no heartbeat).
    pub require_heartbeat: bool,
    /// Largest wheel power allowed.
    pub max_speed: Speed,
    /// Time to ramp a wheel from zero to full power (0.5 s ⇔ 2.0 full scale per second).
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
    pub full_scale_ramp: Duration,
    /// Consecutive failed sensor reads tolerated before `Halted(Fault)`.
    pub max_consecutive_sensor_errors: u32,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            command_timeout: Duration::from_secs(5),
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
    serde(default, deny_unknown_fields)
)]
pub struct BatteryConfig {
    /// Interval between two battery readings.
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
    pub period: Duration,
    /// Filtered voltage under which a low-battery alert is emitted.
    pub warning: Voltage,
    /// Filtered voltage under which the rover halts (after the grace period).
    pub critical: Voltage,
    /// Margin above a threshold required to clear it.
    pub hysteresis: Voltage,
    /// Time the filtered voltage must stay under `critical` before halting.
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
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
    serde(default, deny_unknown_fields)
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
    serde(default, deny_unknown_fields)
)]
pub struct ObstacleAvoidanceConfig {
    /// Pan angle of the side scan positions (left = `+scan_angle`, right = `-scan_angle`).
    pub scan_angle: Angle,
    /// Time left to the servo (and the echo) to settle at each scan position.
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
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
    serde(default, deny_unknown_fields)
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
    #[cfg_attr(feature = "serde", serde(with = "crate::config::duration_format"))]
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
    serde(default, deny_unknown_fields)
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

/// A duration written in a configuration file could not be understood.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid duration {0:?}: expected an integer followed by a unit \
     (ns, us, ms or s), e.g. \"500ms\""
)]
pub struct InvalidDuration(String);

/// Parses a human-readable duration: an unsigned integer immediately
/// followed (optionally after spaces) by a unit among `ns`, `us` (or `µs`),
/// `ms` and `s`, e.g. `"500ms"`, `"2s"`, `"10us"`. Underscores may group
/// digits (`"1_500ms"`).
///
/// Integers only, with an explicit unit, because a configuration typo
/// must not silently scale a safety timeout by a factor of 1000: `"0.5"`
/// or `"500"` are rejected rather than guessed.
///
/// # Errors
/// [`InvalidDuration`] if the text does not follow this grammar or the
/// number does not fit in a `u64`.
///
/// # Example
/// ```
/// use std::time::Duration;
/// use terrarover_core::config::parse_duration;
///
/// assert_eq!(parse_duration("250ms")?, Duration::from_millis(250));
/// assert!(parse_duration("250").is_err());
/// # Ok::<(), terrarover_core::config::InvalidDuration>(())
/// ```
pub fn parse_duration(text: &str) -> Result<Duration, InvalidDuration> {
    // Keep error messages short whatever the input.
    let invalid = || InvalidDuration(text.chars().take(32).collect());
    let trimmed = text.trim();
    let split = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '_'))
        .ok_or_else(invalid)?;
    let (number, unit) = trimmed.split_at(split);
    let digits: String = number.chars().filter(|&c| c != '_').collect();
    if digits.is_empty() {
        return Err(invalid());
    }
    let value: u64 = digits.parse().map_err(|_| invalid())?;
    // `Duration::from_*` take a `u64` and cannot overflow.
    match unit.trim_start() {
        "ns" => Ok(Duration::from_nanos(value)),
        "us" | "µs" => Ok(Duration::from_micros(value)),
        "ms" => Ok(Duration::from_millis(value)),
        "s" => Ok(Duration::from_secs(value)),
        _ => Err(invalid()),
    }
}

/// Formats a duration in the grammar of [`parse_duration`], with the
/// largest unit that represents it exactly (`"2s"`, `"500ms"`, `"10us"`).
#[must_use]
pub fn format_duration(duration: Duration) -> String {
    let nanos = duration.as_nanos();
    if nanos % 1_000_000_000 == 0 {
        format!("{}s", duration.as_secs())
    } else if nanos % 1_000_000 == 0 {
        format!("{}ms", nanos / 1_000_000)
    } else if nanos % 1_000 == 0 {
        format!("{}us", nanos / 1_000)
    } else {
        format!("{nanos}ns")
    }
}

/// `serde` representation of [`Duration`] fields as human-readable strings
/// (`period = "50ms"`), for `#[serde(with = "…")]`.
///
/// The default `serde` form, `{ secs = 0, nanos = 50_000_000 }`, is easy to
/// get wrong by a factor of ten or a thousand when editing a safety timeout
/// by hand; see [`parse_duration`] for the accepted grammar.
#[cfg(feature = "serde")]
pub mod duration_format {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    /// Serializes `duration` with [`format_duration`](super::format_duration).
    ///
    /// # Errors
    /// Those of the serializer.
    pub fn serialize<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&super::format_duration(*duration))
    }

    /// Deserializes a string with [`parse_duration`](super::parse_duration).
    ///
    /// # Errors
    /// The value is not a string or not a valid duration.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        let text = String::deserialize(deserializer)?;
        super::parse_duration(&text).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_parsed_with_their_unit() {
        let cases = [
            ("50ms", Duration::from_millis(50)),
            ("2s", Duration::from_secs(2)),
            ("10us", Duration::from_micros(10)),
            ("10µs", Duration::from_micros(10)),
            ("7ns", Duration::from_nanos(7)),
            (" 1_500 ms ", Duration::from_millis(1_500)),
            ("0s", Duration::ZERO),
        ];
        for (text, expected) in cases {
            assert_eq!(parse_duration(text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn ambiguous_or_malformed_durations_are_rejected() {
        for text in [
            "",
            "500",
            "0.5s",
            "-1s",
            "1h",
            "ms",
            "_ms",
            "1 2ms",
            "5 S",
            "99999999999999999999s",
        ] {
            assert!(parse_duration(text).is_err(), "{text:?}");
        }
        let long = "x".repeat(100);
        assert_eq!(
            parse_duration(&long).unwrap_err(),
            InvalidDuration("x".repeat(32))
        );
    }

    #[test]
    fn durations_are_formatted_with_the_largest_exact_unit() {
        for duration in [
            Duration::from_secs(75),
            Duration::from_millis(250),
            Duration::from_micros(10),
            Duration::from_nanos(1_000_001),
            Duration::ZERO,
        ] {
            assert_eq!(parse_duration(&format_duration(duration)), Ok(duration));
        }
        assert_eq!(format_duration(Duration::from_millis(500)), "500ms");
        assert_eq!(format_duration(Duration::from_secs(2)), "2s");
        assert_eq!(format_duration(Duration::ZERO), "0s");
    }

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
