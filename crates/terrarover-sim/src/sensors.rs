//! Simulated sensors reading the simulated world.
//!
//! Adapter pattern: each type implements a sensor port of
//! `terrarover_core::ports` from the geometry of [`SimWorld`](crate::world::SimWorld).
//! Each one has its own [`FaultInjector`]. Clones share the same state.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use terrarover_core::ports::{
    BatteryMonitor, DistanceSensor, LightReading, LightSensor, LineReading, LineSensor, PortError,
};
use terrarover_core::units::{Distance, Voltage};

use crate::fault::FaultInjector;
use crate::world::Shared;

/// Simulated range finder, aimed along the pan servo direction.
///
/// Adapter pattern: implements the [`DistanceSensor`] port by ray casting
/// against the walls of the simulated world.
#[derive(Debug, Clone)]
pub struct SimDistanceSensor {
    world: Arc<Shared>,
    measurements: Arc<AtomicU64>,
    faults: FaultInjector,
}

impl SimDistanceSensor {
    pub(crate) fn new(world: Arc<Shared>) -> Self {
        Self {
            world,
            measurements: Arc::default(),
            faults: FaultInjector::new(),
        }
    }

    /// Number of successful measurements.
    #[must_use]
    pub fn measurements(&self) -> u64 {
        self.measurements.load(Ordering::Relaxed)
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl DistanceSensor for SimDistanceSensor {
    fn measure(&mut self) -> Result<Option<Distance>, PortError> {
        self.faults.check("sim-distance")?;
        self.measurements.fetch_add(1, Ordering::Relaxed);
        Ok(self.world.synced().measure_distance())
    }

    fn max_range(&self) -> Distance {
        self.world.synced().params.max_range
    }
}

/// Simulated three-sensor line-tracking array.
///
/// Adapter pattern: implements the [`LineSensor`] port from the distance of
/// each sensor to the line drawn in the simulated world.
#[derive(Debug, Clone)]
pub struct SimLineSensor {
    world: Arc<Shared>,
    faults: FaultInjector,
}

impl SimLineSensor {
    pub(crate) fn new(world: Arc<Shared>) -> Self {
        Self {
            world,
            faults: FaultInjector::new(),
        }
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl LineSensor for SimLineSensor {
    fn read(&mut self) -> Result<LineReading, PortError> {
        self.faults.check("sim-line")?;
        Ok(self.world.synced().read_line())
    }
}

/// Simulated pair of photoresistors.
///
/// Adapter pattern: implements the [`LightSensor`] port from the distance of
/// each photoresistor to the simulated light source.
#[derive(Debug, Clone)]
pub struct SimLightSensor {
    world: Arc<Shared>,
    faults: FaultInjector,
}

impl SimLightSensor {
    pub(crate) fn new(world: Arc<Shared>) -> Self {
        Self {
            world,
            faults: FaultInjector::new(),
        }
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl LightSensor for SimLightSensor {
    fn read(&mut self) -> Result<LightReading, PortError> {
        self.faults.check("sim-light")?;
        Ok(self.world.synced().read_light())
    }
}

/// Simulated battery probe returning the voltage set on the world.
///
/// Adapter pattern: implements the [`BatteryMonitor`] port.
#[derive(Debug, Clone)]
pub struct SimBatteryMonitor {
    world: Arc<Shared>,
    faults: FaultInjector,
}

impl SimBatteryMonitor {
    pub(crate) fn new(world: Arc<Shared>) -> Self {
        Self {
            world,
            faults: FaultInjector::new(),
        }
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl BatteryMonitor for SimBatteryMonitor {
    fn voltage(&mut self) -> Result<Voltage, PortError> {
        self.faults.check("sim-battery")?;
        Ok(self.world.synced().battery)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::SimWorld;

    #[test]
    fn battery_follows_the_world_and_faults() {
        let world = SimWorld::builder()
            .battery(Voltage::from_millivolts(7000))
            .build();
        let mut battery = world.battery_monitor().clone();
        assert_eq!(battery.voltage().unwrap(), Voltage::from_millivolts(7000));
        world.set_battery(Voltage::from_millivolts(6000));
        assert_eq!(battery.voltage().unwrap(), Voltage::from_millivolts(6000));
        battery.faults().fail_always();
        assert!(battery.voltage().is_err());
    }

    #[test]
    fn distance_counts_measurements() {
        let world = SimWorld::builder().build();
        let mut sensor = world.distance_sensor().clone();
        assert_eq!(sensor.measure().unwrap(), None);
        assert_eq!(world.distance_sensor().measurements(), 1);
    }
}
