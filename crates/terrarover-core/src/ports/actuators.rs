//! Actuator ports: drive train, servos, buzzer, LED strip and emergency cut-off.

use super::PortError;
use crate::units::{Angle, Rgb, Speed};

/// Power applied to each of the four wheels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WheelSpeeds {
    /// Front-left wheel.
    pub front_left: Speed,
    /// Rear-left wheel.
    pub rear_left: Speed,
    /// Front-right wheel.
    pub front_right: Speed,
    /// Rear-right wheel.
    pub rear_right: Speed,
}

impl WheelSpeeds {
    /// All wheels unpowered (and therefore braked, see [`Drivetrain::set_wheels`]).
    pub const STOPPED: Self = Self::sides(Speed::ZERO, Speed::ZERO);

    /// Same speed for both wheels of each side (skid-steer drive).
    #[must_use]
    pub const fn sides(left: Speed, right: Speed) -> Self {
        Self {
            front_left: left,
            rear_left: left,
            front_right: right,
            rear_right: right,
        }
    }

    /// Returns the four speeds in the order front-left, rear-left, front-right, rear-right.
    #[must_use]
    pub const fn to_array(self) -> [Speed; 4] {
        [
            self.front_left,
            self.rear_left,
            self.front_right,
            self.rear_right,
        ]
    }

    /// Builds the speeds from an array ordered like [`WheelSpeeds::to_array`].
    #[must_use]
    pub const fn from_array(speeds: [Speed; 4]) -> Self {
        Self {
            front_left: speeds[0],
            rear_left: speeds[1],
            front_right: speeds[2],
            rear_right: speeds[3],
        }
    }

    /// Returns `true` if every wheel is at zero power.
    #[must_use]
    pub fn is_stopped(self) -> bool {
        self.to_array().iter().all(|s| s.is_zero())
    }
}

/// Four-wheel drive train.
///
/// Implementations must be safe by default: dropping an implementation that
/// controls real motors must stop them (RAII).
pub trait Drivetrain: Send {
    /// Applies a power ratio to each wheel.
    ///
    /// A zero speed **brakes** that wheel (both H-bridge inputs at full duty,
    /// as the Freenove reference does); it never leaves the wheel free-wheeling.
    /// Use [`Drivetrain::coast`] to release the wheels.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError>;

    /// Actively brakes every wheel (both H-bridge inputs high).
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn brake(&mut self) -> Result<(), PortError>;

    /// Removes power from every wheel (both H-bridge inputs low, free-wheeling).
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered to the motors.
    fn coast(&mut self) -> Result<(), PortError>;
}

/// Single hobby servo.
///
/// Calibration (center pulse, direction, pulse limits) belongs to the adapter:
/// callers only deal with [`Angle`] relative to the mechanical center.
pub trait Servo: Send {
    /// Moves the servo to `angle`. Out-of-range angles are clamped by the adapter
    /// to its calibrated mechanical limits.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered.
    fn set_angle(&mut self, angle: Angle) -> Result<(), PortError>;

    /// Stops sending pulses so the servo no longer holds its position.
    ///
    /// # Errors
    /// Returns [`PortError`] if the command could not be delivered.
    fn release(&mut self) -> Result<(), PortError>;
}

/// On/off sound emitter.
pub trait Buzzer: Send {
    /// Turns the buzzer on (`true`) or off (`false`).
    ///
    /// # Errors
    /// Returns [`PortError`] if the output could not be driven.
    fn set_active(&mut self, active: bool) -> Result<(), PortError>;
}

/// Addressable RGB LED strip.
pub trait LedStrip: Send {
    /// Number of LEDs in the strip.
    fn led_count(&self) -> usize;

    /// Displays `colors`; extra entries are ignored, missing ones are turned off.
    ///
    /// # Errors
    /// Returns [`PortError`] if the frame could not be sent.
    fn write(&mut self, colors: &[Rgb]) -> Result<(), PortError>;
}

/// Last-resort actuator cut-off, independent from the control loop.
///
/// Implementations must use a path that does not share locks or handles with
/// the regular actuator adapters, so that it still works if the control thread
/// is stuck while holding them.
pub trait EmergencyStop: Send + Sync {
    /// Removes power from every actuator (motors and servos). Idempotent.
    ///
    /// # Errors
    /// Returns [`PortError`] if the cut-off command could not be delivered.
    fn cut_all(&self) -> Result<(), PortError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_and_array_round_trip() {
        let left = Speed::from_ratio_saturating(0.3);
        let right = Speed::from_ratio_saturating(-0.4);
        let wheels = WheelSpeeds::sides(left, right);
        assert_eq!(wheels.to_array(), [left, left, right, right]);
        assert_eq!(WheelSpeeds::from_array(wheels.to_array()), wheels);
        assert!(!wheels.is_stopped());
        assert!(WheelSpeeds::STOPPED.is_stopped());
        assert_eq!(WheelSpeeds::default(), WheelSpeeds::STOPPED);
    }
}
