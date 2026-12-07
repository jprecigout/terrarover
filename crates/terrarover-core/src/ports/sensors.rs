//! Sensor ports: range finder, line-tracking array, light sensors and battery probe.

use super::PortError;
use crate::units::{Distance, Voltage};

/// Range finder (ultrasonic on the reference kit).
pub trait DistanceSensor: Send {
    /// Performs one measurement, blocking at most for the echo timeout
    /// derived from [`DistanceSensor::max_range`].
    ///
    /// Returns `Ok(None)` when no echo was received within range.
    ///
    /// # Errors
    /// Returns [`PortError`] on I/O failure, not on a missing echo.
    fn measure(&mut self) -> Result<Option<Distance>, PortError>;

    /// Largest distance the sensor reports.
    fn max_range(&self) -> Distance;
}

/// State of the three line-tracking sensors; `true` means "line detected".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LineReading {
    /// Left sensor.
    pub left: bool,
    /// Center sensor.
    pub center: bool,
    /// Right sensor.
    pub right: bool,
}

impl LineReading {
    /// Builds a reading from the three sensor states.
    #[must_use]
    pub const fn new(left: bool, center: bool, right: bool) -> Self {
        Self {
            left,
            center,
            right,
        }
    }
}

/// Line-tracking sensor array.
pub trait LineSensor: Send {
    /// Reads the debounced state of the three sensors.
    ///
    /// # Errors
    /// Returns [`PortError`] if the inputs could not be read.
    fn read(&mut self) -> Result<LineReading, PortError>;
}

/// Output of the two light sensors; a higher voltage means more light
/// (to be confirmed, see `docs/materiel.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LightReading {
    /// Left photoresistor.
    pub left: Voltage,
    /// Right photoresistor.
    pub right: Voltage,
}

/// Pair of light sensors used by the light-following mode.
pub trait LightSensor: Send {
    /// Reads both sensors.
    ///
    /// # Errors
    /// Returns [`PortError`] if the converter could not be read.
    fn read(&mut self) -> Result<LightReading, PortError>;
}

/// Battery voltage probe.
pub trait BatteryMonitor: Send {
    /// Returns the instantaneous battery voltage (unfiltered: motor current
    /// causes sag, filtering is done by the domain).
    ///
    /// # Errors
    /// Returns [`PortError`] if the converter could not be read.
    fn voltage(&mut self) -> Result<Voltage, PortError>;
}
