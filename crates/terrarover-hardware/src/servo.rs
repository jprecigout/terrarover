//! [`Servo`] adapter on one PCA9685 channel (pan or tilt of the head).
//!
//! The domain speaks in [`Angle`]s relative to the mechanical center; the
//! calibration ([`ServoCalibration`]) turns them into pulse widths:
//!
//! `pulse = center_pulse ± angle × microseconds_per_degree`, `−` when
//! `inverted`, rounded to the microsecond and clamped to
//! `[min_pulse, max_pulse]`.
//!
//! The defaults reproduce the Freenove geometry (`docs/materiel.md` § 4.3):
//! 1/0.09 ≈ 11.1 µs per degree, centers 1389 µs (pan, inverted) and 1611 µs
//! (tilt), measured at `angle = 90` with the default `err = 10` correction used
//! while fitting the horns. Freenove truncates the pulse; rounding is used
//! here (difference below 1 µs, i.e. under one 4.9 µs PWM tick).
//!
//! Like the drive train, the adapter reads the [`TripFlag`] right before every
//! write and refuses it while the flag is raised (ADR 0011).

use std::sync::Arc;

use embedded_hal::i2c::I2c;
use terrarover_core::ports::{PortError, Servo};
use terrarover_core::safety::TripFlag;
use terrarover_core::units::Angle;

use crate::chips::{Pca9685, PulseWidth, PwmChannel, Ticks};
use crate::error::{ConfigError, communication};

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "pca9685-servo";

/// Freenove angle-to-pulse slope: one degree is `1 / 0.09` µs.
const FREENOVE_MICROS_PER_DEGREE: f32 = 100.0 / 9.0;

/// Calibration of one servo.
///
/// No `Default`: pan and tilt differ, see [`ServoCalibration::freenove_pan`]
/// and [`ServoCalibration::freenove_tilt`]. In a configuration file, a servo
/// section is therefore either omitted (Freenove values) or complete.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct ServoCalibration {
    /// PCA9685 output.
    pub channel: PwmChannel,
    /// Pulse width at the mechanical center (angle 0).
    pub center_pulse: PulseWidth,
    /// `true` if a positive angle shortens the pulse (Freenove servo 0).
    pub inverted: bool,
    /// Lowest reachable angle; requests below are clamped.
    pub min_angle: Angle,
    /// Highest reachable angle; requests above are clamped.
    pub max_angle: Angle,
    /// Shortest pulse ever sent.
    pub min_pulse: PulseWidth,
    /// Longest pulse ever sent.
    pub max_pulse: PulseWidth,
    /// Pulse change per degree, in microseconds.
    pub microseconds_per_degree: f32,
}

impl ServoCalibration {
    /// Freenove pan servo (servo 0, channel 8, inverted), limits ±80°.
    #[must_use]
    pub fn freenove_pan() -> Self {
        Self::freenove(8, 1389, true, -80.0, 80.0)
    }

    /// Freenove tilt servo (servo 1, channel 9), limits −20°..=70°.
    #[must_use]
    pub fn freenove_tilt() -> Self {
        Self::freenove(9, 1611, false, -20.0, 70.0)
    }

    fn freenove(channel: u8, center: u16, inverted: bool, min: f32, max: f32) -> Self {
        Self {
            channel: PwmChannel::new_const(channel),
            center_pulse: PulseWidth::from_micros(center),
            inverted,
            // The literals are finite, so the conversion cannot fail.
            min_angle: Angle::from_degrees(min).unwrap_or(Angle::CENTER),
            max_angle: Angle::from_degrees(max).unwrap_or(Angle::CENTER),
            min_pulse: PulseWidth::from_micros(500),
            max_pulse: PulseWidth::from_micros(2500),
            microseconds_per_degree: FREENOVE_MICROS_PER_DEGREE,
        }
    }

    /// Checks the internal consistency of the calibration.
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] naming the first inconsistent field.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |field, reason| Err(ConfigError::Invalid { field, reason });
        if !(self.microseconds_per_degree.is_finite() && self.microseconds_per_degree > 0.0) {
            return invalid("servo.microseconds_per_degree", "must be a positive number");
        }
        if !(self.min_pulse <= self.center_pulse && self.center_pulse <= self.max_pulse) {
            return invalid(
                "servo.center_pulse",
                "must lie within min_pulse..=max_pulse",
            );
        }
        if !(self.min_angle <= Angle::CENTER && Angle::CENTER <= self.max_angle) {
            return invalid("servo.min_angle", "limits must contain the center (0°)");
        }
        Ok(())
    }

    /// Pulse width for `angle`, after clamping to the angle and pulse limits.
    #[must_use]
    pub fn pulse_for(&self, angle: Angle) -> PulseWidth {
        let degrees = angle.clamp(self.min_angle, self.max_angle).degrees();
        let offset = degrees * self.microseconds_per_degree;
        let signed = if self.inverted { -offset } else { offset };
        let pulse = (f32::from(self.center_pulse.as_micros()) + signed)
            .round()
            .clamp(
                f32::from(self.min_pulse.as_micros()),
                f32::from(self.max_pulse.as_micros()),
            );
        // Clamped to two `u16` bounds just above, so the cast is exact.
        PulseWidth::from_micros(pulse as u16)
    }
}

/// [`Servo`] on one PCA9685 channel.
///
/// Adapter pattern: domain [`Angle`] → calibrated pulse → PCA9685 ticks.
///
/// Deliberately **no** `Drop` that releases the servo (unlike the drive
/// train, no RAII here): a head holding its position is harmless, whereas a
/// released tilt servo lets the head fall under its own weight. The head is
/// centred then released by `Rover::shutdown`, and the emergency stop cuts
/// every output anyway.
#[derive(Debug)]
pub struct PcaServo<I2C> {
    pca: Pca9685<I2C>,
    calibration: ServoCalibration,
    trip_flag: Arc<TripFlag>,
}

impl<I2C: I2c> PcaServo<I2C> {
    /// Creates the adapter; nothing is written until the first order.
    ///
    /// # Errors
    /// [`ConfigError`] if the calibration is inconsistent.
    pub fn new(
        pca: Pca9685<I2C>,
        calibration: ServoCalibration,
        trip_flag: Arc<TripFlag>,
    ) -> Result<Self, ConfigError> {
        calibration.validate()?;
        Ok(Self {
            pca,
            calibration,
            trip_flag,
        })
    }

    /// Calibration in use.
    #[must_use]
    pub fn calibration(&self) -> &ServoCalibration {
        &self.calibration
    }

    fn write(&mut self, ticks: Ticks) -> Result<(), PortError> {
        // Same rule as the drive train: no write may follow a watchdog cut-off
        // until the runtime lowers the flag (ADR 0011).
        if self.trip_flag.is_raised() {
            return Err(PortError::Unavailable { device: DEVICE });
        }
        self.pca
            .set_channel(self.calibration.channel, ticks)
            .map_err(|error| communication(DEVICE, "write servo channel", &error))
    }
}

impl<I2C: I2c + Send> Servo for PcaServo<I2C> {
    fn set_angle(&mut self, angle: Angle) -> Result<(), PortError> {
        let ticks = self.pca.ticks_for_pulse(self.calibration.pulse_for(angle));
        self.write(ticks)
    }

    fn release(&mut self) -> Result<(), PortError> {
        // A zero-length pulse keeps the output low: the servo stops holding.
        self.write(Ticks::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips::{I2cAddress, PwmFrequency};
    use embedded_hal::i2c::ErrorKind;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    const ADDR: u8 = 0x40;

    fn deg(value: f32) -> Angle {
        Angle::from_degrees(value).unwrap()
    }

    fn servo(i2c: &Mock, calibration: ServoCalibration, flag: &Arc<TripFlag>) -> PcaServo<Mock> {
        let pca = Pca9685::attach(
            i2c.clone(),
            I2cAddress::new_const(ADDR),
            PwmFrequency::SERVO_50_HZ,
        );
        PcaServo::new(pca, calibration, Arc::clone(flag)).unwrap()
    }

    /// Single-channel write of `ticks` on `channel`.
    fn write(channel: u8, ticks: u16) -> Transaction {
        Transaction::write(
            ADDR,
            vec![
                0x06 + 4 * channel,
                0,
                0,
                (ticks & 0xFF) as u8,
                (ticks >> 8) as u8,
            ],
        )
    }

    #[test]
    fn pulses_follow_freenove_geometry() {
        let pan = ServoCalibration::freenove_pan();
        let tilt = ServoCalibration::freenove_tilt();
        assert_eq!(pan.pulse_for(Angle::CENTER).as_micros(), 1389);
        assert_eq!(tilt.pulse_for(Angle::CENTER).as_micros(), 1611);
        // Freenove pan at 100° (+10° from center): 2500 − int(110 / 0.09) = 1278.
        assert_eq!(pan.pulse_for(deg(10.0)).as_micros(), 1278);
        // Freenove tilt at 70° (−20°): 500 + int(80 / 0.09) = 1388 (truncated);
        // rounding gives 1389.
        assert_eq!(tilt.pulse_for(deg(-20.0)).as_micros(), 1389);
    }

    #[test]
    fn angles_and_pulses_are_clamped() {
        let pan = ServoCalibration::freenove_pan();
        assert_eq!(pan.pulse_for(deg(170.0)), pan.pulse_for(deg(80.0)));
        let wide = ServoCalibration {
            center_pulse: PulseWidth::from_micros(2400),
            ..ServoCalibration::freenove_tilt()
        };
        assert_eq!(wide.pulse_for(deg(60.0)).as_micros(), 2500);
    }

    #[test]
    fn invalid_calibrations_are_rejected() {
        let base = ServoCalibration::freenove_pan();
        for bad in [
            ServoCalibration {
                microseconds_per_degree: f32::NAN,
                ..base
            },
            ServoCalibration {
                microseconds_per_degree: 0.0,
                ..base
            },
            ServoCalibration {
                center_pulse: PulseWidth::from_micros(3000),
                ..base
            },
            ServoCalibration {
                min_angle: deg(5.0),
                ..base
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        assert_eq!(base.validate(), Ok(()));
    }

    #[test]
    fn set_angle_and_release_write_the_channel() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[
            // 1389 µs → 284 ticks on channel 8.
            write(8, 284),
            write(8, 0),
        ]);
        let mut pan = servo(&i2c, ServoCalibration::freenove_pan(), &flag);
        pan.set_angle(Angle::CENTER).unwrap();
        pan.release().unwrap();
        i2c.done();
    }

    #[test]
    fn trip_flag_blocks_writes() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[write(9, 329)]);
        let mut tilt = servo(&i2c, ServoCalibration::freenove_tilt(), &flag);
        flag.raise();
        assert!(matches!(
            tilt.set_angle(Angle::CENTER),
            Err(PortError::Unavailable { .. })
        ));
        assert!(tilt.release().is_err());
        flag.clear();
        tilt.set_angle(Angle::CENTER).unwrap();
        i2c.done();
    }

    #[test]
    fn bus_error_becomes_communication_error() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[write(9, 0).with_error(ErrorKind::Other)]);
        let mut tilt = servo(&i2c, ServoCalibration::freenove_tilt(), &flag);
        assert!(matches!(
            tilt.release(),
            Err(PortError::Communication {
                device: "pca9685-servo",
                ..
            })
        ));
        i2c.done();
    }
}
