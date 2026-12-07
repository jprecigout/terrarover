//! Generic chip drivers written against the `embedded-hal` 1.x I²C trait
//! (ADR 0004), and the hardware-level newtypes they use.
//!
//! The drivers know registers and command bytes, nothing about wheels or
//! servos: the mapping to the rover domain lives in the adapters
//! ([`crate::drivetrain`], [`crate::servo`], [`crate::analog`]). Being generic,
//! they are unit-tested byte by byte with `embedded-hal-mock`, without a
//! Raspberry Pi.
//!
//! Newtype pattern: [`PwmChannel`], [`Ticks`], [`PulseWidth`], [`AdcChannel`],
//! [`I2cAddress`] and [`PwmFrequency`] carry their valid range, so that a raw
//! integer only enters through `TryFrom` (see `docs/design-patterns.md`, § 9).

pub mod ads7830;
pub mod pca9685;

pub use ads7830::{Ads7830, Ads7830Error};
pub use pca9685::Pca9685;

/// Error returned when a raw integer is outside the range of a hardware newtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{kind} {value} is outside the range {min}..={max}")]
pub struct RangeError {
    /// Name of the quantity, e.g. `"PWM channel"`.
    pub kind: &'static str,
    /// Rejected value.
    pub value: u32,
    /// Smallest accepted value.
    pub min: u32,
    /// Largest accepted value.
    pub max: u32,
}

/// Checks `value` against `min..=max`, producing a [`RangeError`] named `kind`.
fn check_range(kind: &'static str, value: u32, min: u32, max: u32) -> Result<(), RangeError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(RangeError {
            kind,
            value,
            min,
            max,
        })
    }
}

/// Implements `TryFrom<$raw>`, `From<Self> for $raw` and the optional serde
/// conversions for a range-checked newtype.
macro_rules! ranged_newtype {
    ($name:ident, $raw:ty, $kind:literal, $min:expr, $max:expr) => {
        impl TryFrom<$raw> for $name {
            type Error = RangeError;

            fn try_from(value: $raw) -> Result<Self, Self::Error> {
                check_range($kind, u32::from(value), $min, $max)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for $raw {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

/// One of the 16 outputs of the PCA9685 (`0..=15`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u8", into = "u8")
)]
pub struct PwmChannel(u8);

impl PwmChannel {
    /// Number of outputs of the chip.
    pub const COUNT: usize = 16;

    /// Channel number, usable as an index in `0..Self::COUNT`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Builds a channel from a compile-time constant.
    ///
    /// # Panics
    /// Panics (at compile time when used in a `const`) if `channel > 15`.
    #[must_use]
    pub const fn new_const(channel: u8) -> Self {
        assert!(channel < 16, "PCA9685 channel out of range");
        Self(channel)
    }
}

ranged_newtype!(PwmChannel, u8, "PWM channel", 0, 15);

/// Length of the high part of a PCA9685 period, in 1/4096 of the period
/// (`0..=4095`, the 12-bit resolution of the chip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Ticks(u16);

impl Ticks {
    /// Output always low.
    pub const ZERO: Self = Self(0);
    /// Longest high time the `ON = 0, OFF = n` encoding allows (4095/4096 of
    /// the period); used by the Freenove reference as "fully on".
    pub const MAX: Self = Self(4095);

    /// Builds a value, saturating anything above 4095.
    #[must_use]
    pub const fn saturating(value: u16) -> Self {
        if value > Self::MAX.0 {
            Self::MAX
        } else {
            Self(value)
        }
    }

    /// Raw 12-bit count.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

ranged_newtype!(Ticks, u16, "PWM tick count", 0, 4095);

/// Servo pulse width, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct PulseWidth(u16);

impl PulseWidth {
    /// Builds a pulse width from microseconds.
    #[must_use]
    pub const fn from_micros(micros: u16) -> Self {
        Self(micros)
    }

    /// Pulse width in microseconds.
    #[must_use]
    pub const fn as_micros(self) -> u16 {
        self.0
    }
}

/// One of the 8 single-ended inputs of the ADS7830 (`0..=7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u8", into = "u8")
)]
pub struct AdcChannel(u8);

impl AdcChannel {
    /// Builds a channel from a compile-time constant.
    ///
    /// # Panics
    /// Panics (at compile time when used in a `const`) if `channel > 7`.
    #[must_use]
    pub const fn new_const(channel: u8) -> Self {
        assert!(channel < 8, "ADS7830 channel out of range");
        Self(channel)
    }

    /// Channel number.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

ranged_newtype!(AdcChannel, u8, "ADC channel", 0, 7);

/// 7-bit I²C address (`0x00..=0x7F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u8", into = "u8")
)]
pub struct I2cAddress(u8);

impl I2cAddress {
    /// Builds an address from a compile-time constant.
    ///
    /// # Panics
    /// Panics (at compile time when used in a `const`) if `address > 0x7F`.
    #[must_use]
    pub const fn new_const(address: u8) -> Self {
        assert!(address <= 0x7F, "I2C address out of 7-bit range");
        Self(address)
    }

    /// Raw 7-bit address.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

ranged_newtype!(I2cAddress, u8, "I2C address", 0, 0x7F);

/// PWM output frequency of the PCA9685, in hertz.
///
/// The range `24..=1526` Hz keeps the prescaler, computed from the 25 MHz
/// internal oscillator, within its 8-bit register and above the datasheet
/// minimum of 3 (24 Hz gives 253, 1526 Hz gives 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u16", into = "u16")
)]
pub struct PwmFrequency(u16);

impl PwmFrequency {
    /// 50 Hz (20 ms period), imposed by the servos and shared by the motors
    /// (`docs/materiel.md` § 4.1).
    pub const SERVO_50_HZ: Self = Self(50);

    /// Frequency in hertz.
    #[must_use]
    pub const fn hertz(self) -> u16 {
        self.0
    }
}

ranged_newtype!(PwmFrequency, u16, "PWM frequency (Hz)", 24, 1526);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newtypes_reject_out_of_range_values() {
        assert_eq!(PwmChannel::try_from(15).map(PwmChannel::index), Ok(15));
        assert_eq!(
            PwmChannel::try_from(16),
            Err(RangeError {
                kind: "PWM channel",
                value: 16,
                min: 0,
                max: 15
            })
        );
        assert!(AdcChannel::try_from(8).is_err());
        assert!(I2cAddress::try_from(0x80).is_err());
        assert_eq!(I2cAddress::try_from(0x40).map(I2cAddress::get), Ok(0x40));
        assert!(PwmFrequency::try_from(23).is_err());
        assert!(PwmFrequency::try_from(1527).is_err());
        assert!(Ticks::try_from(4096).is_err());
        assert_eq!(u16::from(Ticks::try_from(4095).unwrap()), 4095);
    }

    #[test]
    fn ticks_saturate() {
        assert_eq!(Ticks::saturating(5000), Ticks::MAX);
        assert_eq!(Ticks::saturating(12).get(), 12);
    }

    #[test]
    fn range_error_message_is_readable() {
        let err = PwmChannel::try_from(20).unwrap_err();
        assert_eq!(
            err.to_string(),
            "PWM channel 20 is outside the range 0..=15"
        );
    }
}
