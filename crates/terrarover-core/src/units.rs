//! Strongly typed physical quantities used across the rover domain.
//!
//! Newtype pattern: every physical value that crosses a public signature of
//! the core is wrapped in a dedicated type ([`Speed`], [`Angle`],
//! [`Distance`], [`Voltage`], [`Timestamp`], [`Rgb`]). The wrapper carries the
//! invariant (range, unit) and the conversion from a raw number is the single
//! place where it is checked. See `docs/design-patterns.md` § 9.

use std::ops::Neg;
use std::time::Duration;

/// Error returned when a raw value cannot be converted into a unit type.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum UnitError {
    /// The value is NaN or infinite.
    #[error("value is not a finite number")]
    NotFinite,
    /// The value lies outside the accepted range.
    #[error("value {value} is outside the range {min}..={max}")]
    OutOfRange {
        /// Rejected value.
        value: f32,
        /// Inclusive lower bound.
        min: f32,
        /// Inclusive upper bound.
        max: f32,
    },
}

/// Normalized power ratio applied to a wheel or to the whole body, in `-1.0..=1.0`.
///
/// `1.0` is full power forward, `-1.0` full power backward, `0.0` no power.
/// This is a ratio, not a velocity: the kit has no wheel encoders, so the
/// actual ground speed depends on battery voltage, load and surface (ADR 0010).
///
/// Newtype pattern: prevents mixing a speed with an angle or a raw duty cycle.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "f32", into = "f32")
)]
pub struct Speed(f32);

impl Speed {
    /// No power.
    pub const ZERO: Self = Self(0.0);
    /// Full power forward.
    pub const FULL_FORWARD: Self = Self(1.0);
    /// Full power backward.
    pub const FULL_BACKWARD: Self = Self(-1.0);

    /// Creates a speed, clamping `ratio` into `-1.0..=1.0`; NaN becomes [`Speed::ZERO`].
    ///
    /// NaN is mapped to zero rather than to a bound because "no power" is the
    /// only safe interpretation of a corrupted value.
    #[must_use]
    pub fn from_ratio_saturating(ratio: f32) -> Self {
        if ratio.is_nan() {
            Self::ZERO
        } else {
            Self(ratio.clamp(-1.0, 1.0))
        }
    }

    /// Returns the ratio in `-1.0..=1.0`.
    #[must_use]
    pub fn ratio(self) -> f32 {
        self.0
    }

    /// Returns the absolute value of the ratio.
    #[must_use]
    pub fn magnitude(self) -> f32 {
        self.0.abs()
    }

    /// Returns `true` if no power is requested.
    #[must_use]
    pub fn is_zero(self) -> bool {
        self.0 == 0.0
    }

    /// Const constructor for literals known to be in range.
    ///
    /// Only used for crate-internal constants and defaults; the debug
    /// assertion documents the invariant.
    pub(crate) const fn new_unchecked(ratio: f32) -> Self {
        debug_assert!(ratio >= -1.0 && ratio <= 1.0);
        Self(ratio)
    }
}

impl Neg for Speed {
    type Output = Self;

    /// Reverses the direction; the range is symmetric so this never overflows.
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

/// Fallible conversion that rejects values outside `-1.0..=1.0`.
impl TryFrom<f32> for Speed {
    type Error = UnitError;

    fn try_from(ratio: f32) -> Result<Self, Self::Error> {
        if !ratio.is_finite() {
            return Err(UnitError::NotFinite);
        }
        if !(-1.0..=1.0).contains(&ratio) {
            return Err(UnitError::OutOfRange {
                value: ratio,
                min: -1.0,
                max: 1.0,
            });
        }
        Ok(Self(ratio))
    }
}

impl From<Speed> for f32 {
    fn from(speed: Speed) -> Self {
        speed.0
    }
}

/// Angle in degrees, relative to the mechanical center of a servo.
///
/// Convention: `0°` is the mounting center; positive pan turns the head to the
/// left, positive tilt raises it (to be confirmed at calibration, see `docs/materiel.md`).
///
/// Newtype pattern: prevents confusing a centered angle with the Freenove
/// `0..=180` convention or with a pulse width.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "f32", into = "f32")
)]
pub struct Angle(f32);

impl Angle {
    /// The mechanical center.
    pub const CENTER: Self = Self(0.0);

    /// Creates an angle from degrees.
    ///
    /// # Errors
    /// Returns [`UnitError::NotFinite`] if `degrees` is NaN or infinite.
    pub fn from_degrees(degrees: f32) -> Result<Self, UnitError> {
        if degrees.is_finite() {
            Ok(Self(degrees))
        } else {
            Err(UnitError::NotFinite)
        }
    }

    /// Returns the angle in degrees.
    #[must_use]
    pub fn degrees(self) -> f32 {
        self.0
    }

    /// Clamps the angle into `[min, max]`.
    ///
    /// If `min > max` the bounds are swapped instead of panicking: a
    /// misconfigured limit must never crash the control loop.
    #[must_use]
    pub fn clamp(self, min: Angle, max: Angle) -> Self {
        let (low, high) = if min.0 <= max.0 {
            (min.0, max.0)
        } else {
            (max.0, min.0)
        };
        Self(self.0.clamp(low, high))
    }

    /// Const constructor for finite literals (crate-internal constants and defaults).
    pub(crate) const fn new_unchecked(degrees: f32) -> Self {
        Self(degrees)
    }
}

impl TryFrom<f32> for Angle {
    type Error = UnitError;

    fn try_from(degrees: f32) -> Result<Self, Self::Error> {
        Self::from_degrees(degrees)
    }
}

impl From<Angle> for f32 {
    fn from(angle: Angle) -> Self {
        angle.0
    }
}

/// Distance stored in whole millimeters.
///
/// Millimeters keep `Eq`/`Ord`/`Hash` available and exceed the HC-SR04 resolution (~3 mm).
///
/// Newtype pattern: prevents mixing centimeters (Freenove) and millimeters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct Distance(u32);

impl Distance {
    /// Creates a distance from millimeters.
    #[must_use]
    pub const fn from_mm(mm: u32) -> Self {
        Self(mm)
    }

    /// Creates a distance from centimeters, saturating at `u32::MAX` millimeters
    /// (implemented with `cm.saturating_mul(10)`, never overflows).
    #[must_use]
    pub const fn from_cm(cm: u32) -> Self {
        Self(cm.saturating_mul(10))
    }

    /// Returns the distance in millimeters.
    #[must_use]
    pub const fn as_mm(self) -> u32 {
        self.0
    }

    /// Returns the distance in meters.
    #[must_use]
    pub fn as_meters(self) -> f32 {
        // Precision loss above 2^24 mm (~16 km) is irrelevant for a range finder.
        self.0 as f32 / 1000.0
    }
}

/// Electric potential stored in whole millivolts.
///
/// Newtype pattern: prevents mixing volts, millivolts and raw ADC counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct Voltage(u32);

impl Voltage {
    /// Creates a voltage from millivolts.
    #[must_use]
    pub const fn from_millivolts(mv: u32) -> Self {
        Self(mv)
    }

    /// Creates a voltage from volts, rounding to the nearest millivolt.
    ///
    /// # Errors
    /// Returns [`UnitError`] if `volts` is negative or not finite.
    pub fn from_volts(volts: f32) -> Result<Self, UnitError> {
        if !volts.is_finite() {
            return Err(UnitError::NotFinite);
        }
        let millivolts = (volts * 1000.0).round();
        // `u32::MAX as f32` rounds up to 2^32, so `<` (not `<=`) keeps the cast exact.
        if millivolts < 0.0 || millivolts >= u32::MAX as f32 {
            return Err(UnitError::OutOfRange {
                value: volts,
                min: 0.0,
                max: u32::MAX as f32 / 1000.0,
            });
        }
        Ok(Self(millivolts as u32))
    }

    /// Returns the voltage in millivolts.
    #[must_use]
    pub const fn as_millivolts(self) -> u32 {
        self.0
    }

    /// Returns the voltage in volts.
    #[must_use]
    pub fn as_volts(self) -> f32 {
        self.0 as f32 / 1000.0
    }

    /// Returns `self + other`, saturating at `u32::MAX` millivolts.
    #[must_use]
    pub const fn saturating_add(self, other: Voltage) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    /// Returns `|self - other|`.
    #[must_use]
    pub const fn abs_diff(self, other: Voltage) -> Self {
        Self(self.0.abs_diff(other.0))
    }
}

/// Monotonic point in time, measured from an arbitrary origin chosen by the
/// [`Clock`](crate::ports::Clock).
///
/// Unlike `std::time::Instant`, it can be built freely, which makes time-based
/// logic deterministic in tests.
///
/// Newtype pattern over `Duration`: an instant cannot be confused with a delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp(Duration);

impl Timestamp {
    /// Creates a timestamp from the time elapsed since the clock origin.
    #[must_use]
    pub const fn from_elapsed(since_origin: Duration) -> Self {
        Self(since_origin)
    }

    /// Returns the time elapsed since the clock origin.
    #[must_use]
    pub const fn elapsed(self) -> Duration {
        self.0
    }

    /// Returns `self - earlier`, or zero if `earlier` is later than `self`.
    #[must_use]
    pub fn saturating_since(self, earlier: Timestamp) -> Duration {
        self.0.saturating_sub(earlier.0)
    }

    /// Returns `self + delta`, saturating at the maximum representable instant.
    #[must_use]
    pub fn saturating_add(self, delta: Duration) -> Timestamp {
        Self(self.0.checked_add(delta).unwrap_or(Duration::MAX))
    }
}

/// 24-bit color, channel order independent (the LED adapter reorders to GRB).
///
/// Value type grouping the three channels (listed with the newtypes of this module).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Rgb {
    /// Red intensity.
    pub r: u8,
    /// Green intensity.
    pub g: u8,
    /// Blue intensity.
    pub b: u8,
}

impl Rgb {
    /// All channels off.
    pub const OFF: Self = Self::new(0, 0, 0);
    /// Full red, used for alerts.
    pub const RED: Self = Self::new(255, 0, 0);

    /// Creates a color from its three channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_saturates_and_maps_nan_to_zero() {
        assert_eq!(Speed::from_ratio_saturating(2.0), Speed::FULL_FORWARD);
        assert_eq!(Speed::from_ratio_saturating(-7.0), Speed::FULL_BACKWARD);
        assert_eq!(Speed::from_ratio_saturating(f32::NAN), Speed::ZERO);
        assert_eq!(Speed::from_ratio_saturating(0.25).ratio(), 0.25);
        assert_eq!((-Speed::from_ratio_saturating(0.5)).magnitude(), 0.5);
    }

    #[test]
    fn speed_try_from_rejects_out_of_range() {
        assert_eq!(Speed::try_from(0.5).map(Speed::ratio), Ok(0.5));
        assert_eq!(Speed::try_from(f32::INFINITY), Err(UnitError::NotFinite));
        assert!(matches!(
            Speed::try_from(1.01),
            Err(UnitError::OutOfRange { .. })
        ));
    }

    #[test]
    fn angle_rejects_non_finite_and_clamps() {
        assert!(Angle::from_degrees(f32::NAN).is_err());
        let a = Angle::from_degrees(95.0).unwrap();
        let min = Angle::from_degrees(-80.0).unwrap();
        let max = Angle::from_degrees(80.0).unwrap();
        assert_eq!(a.clamp(min, max).degrees(), 80.0);
        // Swapped bounds are tolerated.
        assert_eq!(a.clamp(max, min).degrees(), 80.0);
    }

    #[test]
    fn distance_conversions() {
        assert_eq!(Distance::from_cm(25).as_mm(), 250);
        assert_eq!(Distance::from_cm(u32::MAX).as_mm(), u32::MAX);
        assert!((Distance::from_mm(1500).as_meters() - 1.5).abs() < f32::EPSILON);
        assert!(Distance::from_cm(10) < Distance::from_cm(20));
    }

    #[test]
    fn voltage_conversions() {
        assert_eq!(Voltage::from_volts(7.4).unwrap().as_millivolts(), 7400);
        assert_eq!(Voltage::from_volts(0.0004).unwrap().as_millivolts(), 0);
        assert!(Voltage::from_volts(-1.0).is_err());
        assert_eq!(Voltage::from_volts(f32::NAN), Err(UnitError::NotFinite));
        assert!((Voltage::from_millivolts(6400).as_volts() - 6.4).abs() < 1e-6);
        assert_eq!(
            Voltage::from_millivolts(100).abs_diff(Voltage::from_millivolts(300)),
            Voltage::from_millivolts(200)
        );
    }

    #[test]
    fn timestamp_arithmetic_saturates() {
        let t1 = Timestamp::from_elapsed(Duration::from_millis(100));
        let t2 = Timestamp::from_elapsed(Duration::from_millis(250));
        assert_eq!(t2.saturating_since(t1), Duration::from_millis(150));
        assert_eq!(t1.saturating_since(t2), Duration::ZERO);
        assert_eq!(
            Timestamp::from_elapsed(Duration::MAX)
                .saturating_add(Duration::from_secs(1))
                .elapsed(),
            Duration::MAX
        );
    }
}
