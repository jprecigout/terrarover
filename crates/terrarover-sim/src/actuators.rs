//! Simulated actuators: drive train, servos, emergency cut-off, buzzer and LEDs.
//!
//! Adapter pattern: each type implements a port of `terrarover_core::ports`.
//! The drive train, servos and emergency cut-off write to a simulated PWM
//! board ([`BoardSnapshot`]) that models the PCA9685 behaviour relied upon by
//! the safety chain: a per-channel register cache in the drive train, writes
//! refused while the [`TripFlag`] is raised, and a cut-off that bypasses the
//! cache (ADR 0011).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use terrarover_core::ports::{
    Buzzer, Drivetrain, EmergencyStop, LedStrip, PortError, Servo, WheelSpeeds,
};
use terrarover_core::safety::TripFlag;
use terrarover_core::units::{Angle, Rgb, Speed};

use crate::fault::FaultInjector;
use crate::world::Shared;

/// Locks a mutex, ignoring poisoning (a failed test thread must not cascade).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Physical state of one motor output pair.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum WheelOutput {
    /// Powered with this ratio (never zero: zero means braked).
    Driven(Speed),
    /// Both H-bridge inputs high (active brake).
    Braked,
    /// Both inputs low (free-wheeling), the state after a cut-off.
    #[default]
    Coasting,
}

impl WheelOutput {
    /// Output produced by a `set_wheels` request: zero power brakes.
    fn from_speed(speed: Speed) -> Self {
        if speed.is_zero() {
            Self::Braked
        } else {
            Self::Driven(speed)
        }
    }
}

/// Physical state of one servo output.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ServoOutput {
    /// Pulses sent for this angle.
    Holding(Angle),
    /// No pulse.
    #[default]
    Released,
}

/// Outputs physically present on the simulated PWM board.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoardSnapshot {
    /// Wheels in the order front-left, rear-left, front-right, rear-right.
    pub wheels: [WheelOutput; 4],
    /// Pan servo.
    pub pan: ServoOutput,
    /// Tilt servo.
    pub tilt: ServoOutput,
    /// Number of emergency cut-offs applied.
    pub cut_count: u32,
}

/// Order received by [`SimDrivetrain`], recorded even when refused.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrivetrainCall {
    /// `set_wheels`.
    SetWheels(WheelSpeeds),
    /// `brake`.
    Brake,
    /// `coast`.
    Coast,
}

#[derive(Debug, Default)]
struct DrivetrainLog {
    calls: Vec<DrivetrainCall>,
    /// Last outputs written, per wheel; `None` = unknown (must rewrite).
    cache: Option<[WheelOutput; 4]>,
    seen_trips: u64,
    channel_writes: u64,
}

/// Simulated [`Drivetrain`], modelled on `PcaDrivetrain`.
///
/// - only wheels whose output changed are written to the board (register cache);
/// - the cache is invalidated when the [`TripFlag`] trip count changed since
///   the last write (someone else cut the outputs) and after a failed write;
/// - every write is refused with [`PortError::Unavailable`] while the flag is raised.
///
/// Adapter pattern. Clones share the same state.
#[derive(Debug, Clone)]
pub struct SimDrivetrain {
    world: Arc<Shared>,
    trip_flag: Arc<TripFlag>,
    log: Arc<Mutex<DrivetrainLog>>,
    faults: FaultInjector,
}

impl SimDrivetrain {
    const DEVICE: &'static str = "sim-drivetrain";

    pub(crate) fn new(world: Arc<Shared>, trip_flag: Arc<TripFlag>) -> Self {
        Self {
            world,
            trip_flag,
            log: Arc::default(),
            faults: FaultInjector::new(),
        }
    }

    /// Every order received so far, including refused ones.
    #[must_use]
    pub fn calls(&self) -> Vec<DrivetrainCall> {
        lock(&self.log).calls.clone()
    }

    /// Number of orders received so far.
    #[must_use]
    pub fn call_count(&self) -> usize {
        lock(&self.log).calls.len()
    }

    /// Number of per-wheel register writes actually performed on the board.
    #[must_use]
    pub fn channel_writes(&self) -> u64 {
        lock(&self.log).channel_writes
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }

    fn write(&self, call: DrivetrainCall, outputs: [WheelOutput; 4]) -> Result<(), PortError> {
        let mut log = lock(&self.log);
        log.calls.push(call);

        if let Err(error) = self.faults.check(Self::DEVICE) {
            // The real register state is unknown after a failed transaction.
            log.cache = None;
            return Err(error);
        }
        // Same order as the hardware adapter: check the flag right before the write.
        if self.trip_flag.is_raised() {
            return Err(PortError::Unavailable {
                device: Self::DEVICE,
            });
        }
        let trips = self.trip_flag.trip_count();
        if trips != log.seen_trips {
            // An external cut-off happened: the cache no longer reflects the board.
            log.cache = None;
            log.seen_trips = trips;
        }

        let mut world = self.world.synced();
        for (i, output) in outputs.iter().enumerate() {
            if log.cache.is_none_or(|cache| cache[i] != *output) {
                world.board.wheels[i] = *output;
                log.channel_writes += 1;
            }
        }
        log.cache = Some(outputs);
        Ok(())
    }
}

impl Drivetrain for SimDrivetrain {
    fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError> {
        self.write(
            DrivetrainCall::SetWheels(speeds),
            speeds.to_array().map(WheelOutput::from_speed),
        )
    }

    fn brake(&mut self) -> Result<(), PortError> {
        self.write(DrivetrainCall::Brake, [WheelOutput::Braked; 4])
    }

    fn coast(&mut self) -> Result<(), PortError> {
        self.write(DrivetrainCall::Coast, [WheelOutput::Coasting; 4])
    }
}

/// Which head axis a [`SimServo`] drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    Pan,
    Tilt,
}

/// Order received by [`SimServo`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ServoCall {
    /// `set_angle` with the requested (unclamped) angle.
    SetAngle(Angle),
    /// `release`.
    Release,
}

/// Simulated [`Servo`] with ±90° calibrated limits.
///
/// Refuses writes while the [`TripFlag`] is raised, like `PcaServo`.
/// Adapter pattern. Clones share the same state.
#[derive(Debug, Clone)]
pub struct SimServo {
    world: Arc<Shared>,
    trip_flag: Arc<TripFlag>,
    axis: Axis,
    calls: Arc<Mutex<Vec<ServoCall>>>,
    faults: FaultInjector,
}

impl SimServo {
    const DEVICE: &'static str = "sim-servo";
    /// Mechanical limit of the simulated servo, in degrees either side of the center.
    const LIMIT_DEGREES: f32 = 90.0;

    pub(crate) fn pan(world: Arc<Shared>, trip_flag: Arc<TripFlag>) -> Self {
        Self::new(world, trip_flag, Axis::Pan)
    }

    pub(crate) fn tilt(world: Arc<Shared>, trip_flag: Arc<TripFlag>) -> Self {
        Self::new(world, trip_flag, Axis::Tilt)
    }

    fn new(world: Arc<Shared>, trip_flag: Arc<TripFlag>, axis: Axis) -> Self {
        Self {
            world,
            trip_flag,
            axis,
            calls: Arc::default(),
            faults: FaultInjector::new(),
        }
    }

    /// Every order received so far, including refused ones.
    #[must_use]
    pub fn calls(&self) -> Vec<ServoCall> {
        lock(&self.calls).clone()
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }

    fn write(&self, call: ServoCall, output: ServoOutput) -> Result<(), PortError> {
        lock(&self.calls).push(call);
        self.faults.check(Self::DEVICE)?;
        if self.trip_flag.is_raised() {
            return Err(PortError::Unavailable {
                device: Self::DEVICE,
            });
        }
        let mut world = self.world.synced();
        match self.axis {
            Axis::Pan => world.board.pan = output,
            Axis::Tilt => world.board.tilt = output,
        }
        Ok(())
    }
}

impl Servo for SimServo {
    fn set_angle(&mut self, angle: Angle) -> Result<(), PortError> {
        let limit = Self::LIMIT_DEGREES;
        let clamped = angle.clamp(
            Angle::from_degrees(-limit).unwrap_or(Angle::CENTER),
            Angle::from_degrees(limit).unwrap_or(Angle::CENTER),
        );
        self.write(ServoCall::SetAngle(angle), ServoOutput::Holding(clamped))
    }

    fn release(&mut self) -> Result<(), PortError> {
        self.write(ServoCall::Release, ServoOutput::Released)
    }
}

/// Simulated [`EmergencyStop`]: sets every board output to coasting/released
/// without going through the drive-train cache, like the dedicated I²C
/// descriptor of `PcaEmergencyStop`.
///
/// Adapter pattern. Clones share the same state.
#[derive(Debug, Clone)]
pub struct SimEmergencyStop {
    world: Arc<Shared>,
    faults: FaultInjector,
}

impl SimEmergencyStop {
    const DEVICE: &'static str = "sim-emergency-stop";

    pub(crate) fn new(world: Arc<Shared>) -> Self {
        Self {
            world,
            faults: FaultInjector::new(),
        }
    }

    /// Number of cut-offs applied so far.
    #[must_use]
    pub fn cut_count(&self) -> u32 {
        self.world.synced().board.cut_count
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl EmergencyStop for SimEmergencyStop {
    fn cut_all(&self) -> Result<(), PortError> {
        self.faults.check(Self::DEVICE)?;
        let mut world = self.world.synced();
        world.board.wheels = [WheelOutput::Coasting; 4];
        world.board.pan = ServoOutput::Released;
        world.board.tilt = ServoOutput::Released;
        world.board.cut_count += 1;
        Ok(())
    }
}

/// Simulated [`Buzzer`] recording every state written.
///
/// Adapter pattern. Clones share the same state.
#[derive(Debug, Clone, Default)]
pub struct SimBuzzer {
    history: Arc<Mutex<Vec<bool>>>,
    faults: FaultInjector,
}

impl SimBuzzer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Every state written so far.
    #[must_use]
    pub fn history(&self) -> Vec<bool> {
        lock(&self.history).clone()
    }

    /// Last state written (`false` if never written).
    #[must_use]
    pub fn is_active(&self) -> bool {
        lock(&self.history).last().copied().unwrap_or(false)
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl Buzzer for SimBuzzer {
    fn set_active(&mut self, active: bool) -> Result<(), PortError> {
        self.faults.check("sim-buzzer")?;
        lock(&self.history).push(active);
        Ok(())
    }
}

/// Simulated [`LedStrip`] keeping the frames written.
///
/// Adapter pattern. Clones share the same state.
#[derive(Debug, Clone)]
pub struct SimLedStrip {
    count: usize,
    frames: Arc<Mutex<Vec<Vec<Rgb>>>>,
    faults: FaultInjector,
}

impl SimLedStrip {
    pub(crate) fn new(count: usize) -> Self {
        Self {
            count,
            frames: Arc::default(),
            faults: FaultInjector::new(),
        }
    }

    /// Colors currently displayed (all off if nothing was written).
    #[must_use]
    pub fn current(&self) -> Vec<Rgb> {
        lock(&self.frames)
            .last()
            .cloned()
            .unwrap_or_else(|| vec![Rgb::OFF; self.count])
    }

    /// Number of frames written so far.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        lock(&self.frames).len()
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }
}

impl LedStrip for SimLedStrip {
    fn led_count(&self) -> usize {
        self.count
    }

    fn write(&mut self, colors: &[Rgb]) -> Result<(), PortError> {
        self.faults.check("sim-leds")?;
        // Port contract: extra entries ignored, missing ones turned off.
        let frame = (0..self.count)
            .map(|i| colors.get(i).copied().unwrap_or(Rgb::OFF))
            .collect();
        lock(&self.frames).push(frame);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::SimWorld;

    fn s(r: f32) -> Speed {
        Speed::from_ratio_saturating(r)
    }

    #[test]
    fn zero_speed_brakes_and_cache_skips_unchanged_wheels() {
        let world = SimWorld::builder().build();
        let mut drive = world.drivetrain().clone();
        drive
            .set_wheels(WheelSpeeds::sides(s(0.5), Speed::ZERO))
            .unwrap();
        assert_eq!(world.board().wheels[0], WheelOutput::Driven(s(0.5)));
        assert_eq!(world.board().wheels[2], WheelOutput::Braked);
        assert_eq!(drive.channel_writes(), 4);
        drive
            .set_wheels(WheelSpeeds::sides(s(0.5), s(0.2)))
            .unwrap();
        assert_eq!(drive.channel_writes(), 6, "only the right side changed");
    }

    #[test]
    fn stale_cache_without_trip_count_change_skips_rewrite() {
        // Documents the hazard the trip counter protects against: a cut-off
        // not signalled through the flag leaves the cache wrong.
        let world = SimWorld::builder().build();
        let mut drive = world.drivetrain().clone();
        drive.brake().unwrap();
        world.emergency_stop().cut_all().unwrap();
        drive.brake().unwrap();
        assert_eq!(world.board().wheels, [WheelOutput::Coasting; 4]);
    }

    #[test]
    fn trip_flag_refuses_writes_and_invalidates_cache() {
        let world = SimWorld::builder().build();
        let flag = world.trip_flag();
        let mut drive = world.drivetrain().clone();
        let mut pan = world.pan().clone();
        drive.brake().unwrap();

        flag.raise();
        world.emergency_stop().cut_all().unwrap();
        assert!(matches!(drive.brake(), Err(PortError::Unavailable { .. })));
        assert!(matches!(
            pan.set_angle(Angle::CENTER),
            Err(PortError::Unavailable { .. })
        ));

        flag.clear();
        drive.brake().unwrap();
        assert_eq!(world.board().wheels, [WheelOutput::Braked; 4]);
        assert_eq!(world.emergency_stop().cut_count(), 1);
    }

    #[test]
    fn failed_write_invalidates_cache() {
        let world = SimWorld::builder().build();
        let mut drive = world.drivetrain().clone();
        drive.brake().unwrap();
        drive.faults().fail_always();
        assert!(drive.brake().is_err());
        drive.faults().heal();
        world.emergency_stop().cut_all().unwrap();
        // Cache was dropped by the failure, so this brake is really written.
        drive.brake().unwrap();
        assert_eq!(world.board().wheels, [WheelOutput::Braked; 4]);
        assert_eq!(drive.call_count(), 3);
    }

    #[test]
    fn servo_clamps_and_releases() {
        let world = SimWorld::builder().build();
        let mut pan = world.pan().clone();
        pan.set_angle(Angle::from_degrees(120.0).unwrap()).unwrap();
        assert_eq!(
            world.board().pan,
            ServoOutput::Holding(Angle::from_degrees(90.0).unwrap())
        );
        pan.release().unwrap();
        assert_eq!(world.board().pan, ServoOutput::Released);
        assert_eq!(pan.calls().len(), 2);
    }

    #[test]
    fn indicators_record_and_fill_frames() {
        let world = SimWorld::builder().build();
        let mut leds = world.leds().clone();
        leds.write(&[Rgb::RED]).unwrap();
        let current = world.leds().current();
        assert_eq!(current.len(), 8);
        assert_eq!(current[0], Rgb::RED);
        assert_eq!(current[1], Rgb::OFF);
        let mut buzzer = world.buzzer().clone();
        buzzer.set_active(true).unwrap();
        assert!(world.buzzer().is_active());
    }
}
