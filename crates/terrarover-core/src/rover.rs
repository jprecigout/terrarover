//! Application facade of the rover.
//!
//! [`Rover`] owns every driven port and orchestrates one control cycle per
//! [`Rover::tick`]: safety rules → lazy sensor reads → active mode →
//! speed governor → actuators → events. Commands enter through
//! [`Rover::handle_command`], which only updates the state machine and the
//! stored intents; actuator writes happen in `tick` (and in the shutdown
//! sequence), with one documented exception: the test brake of a `Resume`
//! from `Halted(Fault)` (ADR 0013).

use std::sync::Arc;
use std::time::Duration;

use crate::command::{Command, CommandRejected, DriveCommand, HeadPose, ModeKind, Request};
use crate::config::RoverConfig;
use crate::event::{IndicatorRequest, RoverEvent, RoverObserver, SafetyTrip, Telemetry};
use crate::head::{HeadController, HeadOwner};
use crate::modes::{self, DriveMode, ModeInput, SensorSet, SensorSnapshot};
use crate::ports::{
    BatteryMonitor, Clock, DistanceSensor, Drivetrain, EmergencyStop, LightSensor, LineSensor,
    PortError, Servo, WheelSpeeds,
};
use crate::safety::{BatteryFilter, BatteryGuard, BatteryLevel, Deadline, SpeedGovernor};
use crate::state::{HaltReason, RoverState, Transition, Trigger};
use crate::units::{Angle, Timestamp};

/// Every port the rover needs, injected at construction.
///
/// Buzzer and LEDs are deliberately absent (owned by
/// [`IndicatorObserver`](crate::event::IndicatorObserver), ADR 0012), as is
/// the camera (consumed by the video server).
pub struct RoverPorts {
    /// Four-wheel drive train.
    pub drivetrain: Box<dyn Drivetrain>,
    /// Horizontal head servo.
    pub pan: Box<dyn Servo>,
    /// Vertical head servo.
    pub tilt: Box<dyn Servo>,
    /// Range finder.
    pub distance: Box<dyn DistanceSensor>,
    /// Line-tracking array.
    pub line: Box<dyn LineSensor>,
    /// Photoresistors.
    pub light: Box<dyn LightSensor>,
    /// Battery probe.
    pub battery: Box<dyn BatteryMonitor>,
    /// Independent actuator cut-off.
    pub emergency: Arc<dyn EmergencyStop>,
    /// Time source.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for RoverPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoverPorts").finish_non_exhaustive()
    }
}

/// Summary returned by each tick, used by the runtime to decide whether to continue.
#[derive(Debug, Clone, PartialEq)]
pub struct RoverStatus {
    /// State after the tick.
    pub state: RoverState,
    /// `true` once the rover has completed [`Command::Shutdown`].
    pub finished: bool,
}

/// Error raised while building the rover.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RoverError {
    /// The configuration is inconsistent.
    #[error("invalid configuration: {0}")]
    InvalidConfig(&'static str),
    /// Initial safe positioning of the actuators failed.
    #[error("actuator initialisation failed")]
    Init(#[source] PortError),
}

/// Application facade of the rover: the single entry point used by the runtime.
///
/// Facade pattern: hides ports, state machine, modes and safety rules behind
/// `handle_command` (`handle_request` for correlated requests, ADR 0016) /
/// `tick`. Owns its ports; dropping it brakes the motors and releases the
/// head (RAII pattern).
pub struct Rover {
    ports: RoverPorts,
    config: RoverConfig,
    state: RoverState,
    /// Active strategy; `Some` exactly when `state` is `Active`.
    mode: Option<Box<dyn DriveMode>>,
    head: HeadController,
    governor: SpeedGovernor,
    command_deadline: Deadline,
    link_deadline: Deadline,
    battery_filter: BatteryFilter,
    battery_guard: BatteryGuard,
    next_battery_read: Timestamp,
    battery_errors: u32,
    sensor_errors: u32,
    operator: Option<(DriveCommand, Timestamp)>,
    observers: Vec<Box<dyn RoverObserver>>,
    /// Last successful sensor values, for telemetry.
    last_sensors: SensorSnapshot,
    applied: WheelSpeeds,
    /// A brake must be written at the next opportunity (entering Idle/Halted).
    brake_pending: bool,
    last_tick: Option<Timestamp>,
    next_telemetry: Timestamp,
    finished: bool,
}

impl Rover {
    /// Builds the rover, brakes the motors and centers the head.
    ///
    /// # Errors
    /// Returns [`RoverError`] if the configuration is invalid or the actuators
    /// cannot be put in a safe position.
    pub fn new(mut ports: RoverPorts, config: RoverConfig) -> Result<Self, RoverError> {
        config.validate()?;

        // `Booting` only exists here: a failure is reported as an error
        // (the binary then calls `cut_all()`) instead of a `Halted` state.
        ports.drivetrain.brake().map_err(RoverError::Init)?;
        ports
            .pan
            .set_angle(Angle::CENTER)
            .map_err(RoverError::Init)?;
        ports
            .tilt
            .set_angle(Angle::CENTER)
            .map_err(RoverError::Init)?;

        let now = ports.clock.now();
        let mut head = HeadController::new(config.head);
        head.mark_written(HeadPose::CENTER);
        let state = match RoverState::Booting.on(Trigger::Initialized) {
            Transition::To(state) => state,
            // `Booting --Initialized--> Idle` is part of the transition table
            // (checked by the exhaustive state tests).
            Transition::Stay | Transition::Rejected(_) => RoverState::Idle,
        };

        Ok(Self {
            governor: SpeedGovernor::new(config.safety.max_speed, config.safety.full_scale_ramp),
            command_deadline: Deadline::new(config.safety.command_timeout),
            link_deadline: Deadline::new(config.safety.link_timeout),
            battery_filter: BatteryFilter::new(),
            battery_guard: BatteryGuard::new(config.battery),
            next_battery_read: now,
            battery_errors: 0,
            sensor_errors: 0,
            operator: None,
            observers: Vec::new(),
            last_sensors: SensorSnapshot::default(),
            applied: WheelSpeeds::STOPPED,
            brake_pending: false,
            last_tick: None,
            next_telemetry: now,
            finished: false,
            mode: None,
            head,
            state,
            config,
            ports,
        })
    }

    /// Registers an observer notified of every [`RoverEvent`].
    pub fn subscribe(&mut self, observer: Box<dyn RoverObserver>) {
        self.observers.push(observer);
    }

    /// Current state.
    #[must_use]
    pub fn state(&self) -> RoverState {
        self.state
    }

    /// Wheel powers last written to the drive train.
    #[must_use]
    pub fn applied_wheels(&self) -> WheelSpeeds {
        self.applied
    }

    /// Current head target (clamped to the software limits).
    #[must_use]
    pub fn head_target(&self) -> HeadPose {
        self.head.target()
    }

    /// Applies a command immediately to the state machine and to the stored
    /// intents (drive, head, mode). Does not write to the actuators: writes
    /// happen in [`Rover::tick`], which the runtime calls right after draining
    /// the command channel. Indicator commands become
    /// [`RoverEvent::IndicatorRequested`].
    ///
    /// Single exception (ADR 0013): `Resume` from `Halted(Fault)` performs a
    /// test `brake()` (a safe write) to check that the fault has cleared; the
    /// `Resume` is rejected immediately if that brake fails.
    ///
    /// `Resume` is also rejected, whatever the halt reason, while the battery
    /// is critical (filtered voltage under critical + hysteresis).
    ///
    /// # Errors
    /// Returns [`CommandRejected`] if the command is not allowed now; a
    /// [`RoverEvent::CommandRejected`] is emitted as well.
    pub fn handle_command(&mut self, command: Command) -> Result<(), CommandRejected> {
        let now = self.ports.clock.now();
        let result = self.dispatch(&command, now);
        if let Err(reason) = result {
            tracing::debug!(?command, %reason, "command rejected");
            self.emit(&RoverEvent::CommandRejected { command, reason });
        }
        result
    }

    /// Handles a [`Request`]: like [`Rover::handle_command`], then, if the
    /// request carries an identifier, publishes
    /// [`RoverEvent::CommandOutcome`] with the result (ADR 0016), so that the
    /// adapter that sent it can acknowledge the outcome to its client.
    ///
    /// # Errors
    /// Same as [`Rover::handle_command`]; on refusal,
    /// [`RoverEvent::CommandRejected`] is emitted before the outcome.
    pub fn handle_request(&mut self, request: Request) -> Result<(), CommandRejected> {
        let Request { id, command } = request;
        let result = self.handle_command(command);
        if let Some(id) = id {
            self.emit(&RoverEvent::CommandOutcome { id, result });
        }
        result
    }

    /// Runs one control cycle. Never fails: port errors become state transitions
    /// (`Halted(Fault)`) and events.
    pub fn tick(&mut self) -> RoverStatus {
        let now = self.ports.clock.now();
        // Ramp time base. Capped so that a late cycle (after a stall) cannot
        // turn into a single large acceleration step.
        let elapsed = self
            .last_tick
            .map_or(self.config.control.period, |last| {
                now.saturating_since(last)
            })
            .min(self.config.control.period.saturating_mul(2));
        self.last_tick = Some(now);

        if self.state == RoverState::ShuttingDown {
            self.finish_shutdown();
            return self.status();
        }

        self.supervise_battery(now);
        self.check_deadlines(now);

        match self.state {
            RoverState::Active(_) => self.drive(now, elapsed),
            // The watchdog already cut the actuators and the trip flag makes
            // every write fail: writing here would only turn the halt into a
            // `Fault` (ADR 0011).
            RoverState::Halted(HaltReason::LoopStalled) => {}
            _ => self.hold_safe(now),
        }

        self.publish_telemetry(now);
        self.status()
    }

    /// Brakes, centers then releases the head, and emits the transition to
    /// `ShuttingDown` (the indicator observer turns buzzer and LEDs off).
    /// Idempotent; also invoked by `Drop` on a best-effort basis.
    pub fn shutdown(&mut self) {
        if self.state != RoverState::ShuttingDown {
            let now = self.ports.clock.now();
            // `Shutdown` is accepted from every other state.
            let _ = self.apply_trigger(Trigger::Shutdown, now);
        }
        self.finish_shutdown();
    }

    fn status(&self) -> RoverStatus {
        RoverStatus {
            state: self.state,
            finished: self.finished,
        }
    }

    fn emit(&mut self, event: &RoverEvent) {
        for observer in &mut self.observers {
            observer.on_event(event);
        }
    }

    /// Translates a command into triggers and intents.
    fn dispatch(&mut self, command: &Command, now: Timestamp) -> Result<(), CommandRejected> {
        // Any operator message is a proof of life for the link timeout.
        if !matches!(command, Command::LinkLost | Command::WatchdogTripped) {
            self.link_deadline.refresh(now);
        }

        match *command {
            Command::Drive(drive) => {
                self.apply_trigger(Trigger::DriveRequested, now)?;
                self.operator = Some((drive, now));
                self.command_deadline.refresh(now);
                Ok(())
            }
            Command::Stop => self.apply_trigger(Trigger::StopRequested, now),
            Command::SetMode(kind) => self.apply_trigger(Trigger::ModeRequested(kind), now),
            Command::PointHead(pose) => match self.state {
                RoverState::Idle | RoverState::Active(_) => self.head.request_operator(pose),
                _ => Err(CommandRejected::NotAllowedInState),
            },
            Command::SetBuzzer(on) => self.request_indicator(IndicatorRequest::Buzzer(on)),
            Command::SetLeds(color) => self.request_indicator(IndicatorRequest::Leds(color)),
            Command::Heartbeat => Ok(()),
            Command::LinkLost => {
                self.link_deadline.disarm();
                self.apply_trigger(Trigger::LinkLost, now)
            }
            Command::WatchdogTripped => {
                let before = self.state;
                self.apply_trigger(Trigger::WatchdogTripped, now)?;
                if before != self.state {
                    self.emit(&RoverEvent::SafetyTripped(SafetyTrip::LoopStalled));
                }
                Ok(())
            }
            Command::EmergencyStop => {
                self.apply_trigger(Trigger::Halt(HaltReason::EmergencyStop), now)
            }
            Command::Resume => {
                let cause_cleared = self.halt_cause_cleared();
                self.apply_trigger(Trigger::Resume { cause_cleared }, now)
            }
            Command::Shutdown => self.apply_trigger(Trigger::Shutdown, now),
        }
    }

    fn request_indicator(&mut self, request: IndicatorRequest) -> Result<(), CommandRejected> {
        if self.state == RoverState::ShuttingDown {
            return Err(CommandRejected::NotAllowedInState);
        }
        self.emit(&RoverEvent::IndicatorRequested(request));
        Ok(())
    }

    /// Returns `true` while the battery forbids leaving a halt: filtered
    /// voltage under critical + hysteresis, or a critical episode in progress
    /// (grace period running). Unknown voltage does not block.
    fn battery_blocks_resume(&self) -> bool {
        self.battery_guard.is_below_critical()
            || self
                .battery_filter
                .median()
                .is_some_and(|filtered| !self.battery_guard.is_recovered(filtered))
    }

    /// Evaluates whether the current halt cause is gone (only meaningful in `Halted`).
    fn halt_cause_cleared(&mut self) -> bool {
        // Whatever the recorded reason, a critical battery forbids resuming:
        // the state machine keeps only the first halt reason, so a battery
        // that became critical while halted for another reason must still
        // be checked here. Evaluated first so that no test brake is written.
        if self.state.is_halted() && self.battery_blocks_resume() {
            return false;
        }
        match self.state {
            RoverState::Halted(HaltReason::EmergencyStop | HaltReason::LoopStalled) => true,
            // Recovery itself was checked above; an unknown voltage is not enough.
            RoverState::Halted(HaltReason::BatteryCritical) => {
                self.battery_filter.median().is_some()
            }
            // A test brake proves the drive train answers again; braking is
            // the safe direction, so this write is acceptable outside `tick`
            // (ADR 0013).
            RoverState::Halted(HaltReason::Fault) => match self.ports.drivetrain.brake() {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "test brake failed, fault not cleared");
                    false
                }
            },
            _ => false,
        }
    }

    /// Runs the pure transition function and performs the side effects of
    /// the new state on the stored intents (never on the actuators).
    fn apply_trigger(&mut self, trigger: Trigger, now: Timestamp) -> Result<(), CommandRejected> {
        match self.state.on(trigger) {
            Transition::Rejected(reason) => Err(reason),
            Transition::Stay => Ok(()),
            Transition::To(next) => {
                self.enter(next, now);
                Ok(())
            }
        }
    }

    fn enter(&mut self, next: RoverState, now: Timestamp) {
        let from = self.state;
        if from == next {
            // `Active(k) → Active(k)`: keep the running mode and its timers.
            return;
        }
        self.state = next;
        self.operator = None;

        match next {
            RoverState::Active(kind) => {
                let mut mode = modes::create(kind, &self.config.modes);
                mode.on_enter(now);
                self.head.set_owner(if mode.controls_head() {
                    HeadOwner::Mode
                } else {
                    HeadOwner::Operator
                });
                // The command timeout only guards manual driving.
                if mode.kind() == ModeKind::Manual {
                    self.command_deadline.refresh(now);
                } else {
                    self.command_deadline.disarm();
                }
                self.mode = Some(mode);
            }
            RoverState::Halted(HaltReason::LoopStalled) => {
                self.leave_active();
                // Already cut by the supervisor: no brake (it would be refused
                // by the trip flag) and the real outputs are now unknown.
                self.brake_pending = false;
                self.applied = WheelSpeeds::STOPPED;
                self.governor.reset();
                self.head.invalidate();
            }
            RoverState::Idle => {
                self.leave_active();
                self.brake_pending = true;
                self.sensor_errors = 0;
                self.battery_errors = 0;
            }
            RoverState::Halted(_) | RoverState::Booting => {
                self.leave_active();
                self.brake_pending = true;
            }
            RoverState::ShuttingDown => {
                self.leave_active();
            }
        }

        tracing::info!(?from, to = ?next, "rover state changed");
        self.emit(&RoverEvent::StateChanged {
            from,
            to: next,
            at: now,
        });
    }

    fn leave_active(&mut self) {
        self.mode = None;
        self.command_deadline.disarm();
        self.head.set_owner(HeadOwner::Operator);
    }

    /// Reads the battery every `battery.period` and applies the battery rules.
    fn supervise_battery(&mut self, now: Timestamp) {
        if now < self.next_battery_read {
            return;
        }
        self.next_battery_read = now.saturating_add(self.config.battery.period);

        match self.ports.battery.voltage() {
            Ok(voltage) => {
                self.battery_errors = 0;
                self.battery_filter.push(voltage);
            }
            Err(error) => {
                tracing::warn!(%error, "battery read failed");
                // Saturating: a probe dead for years must not overflow (and
                // panic in debug builds) inside the control loop.
                self.battery_errors = self.battery_errors.saturating_add(1);
                if self.battery_errors > self.config.safety.max_consecutive_sensor_errors {
                    let _ = self.apply_trigger(Trigger::Halt(HaltReason::Fault), now);
                }
                return;
            }
        }

        let Some(filtered) = self.battery_filter.median() else {
            return;
        };
        let assessment = self.battery_guard.assess(filtered, now);
        if assessment.newly_low {
            self.emit(&RoverEvent::BatteryLow(filtered));
        }
        if assessment.level == BatteryLevel::Critical
            && matches!(self.state, RoverState::Idle | RoverState::Active(_))
        {
            self.emit(&RoverEvent::SafetyTripped(SafetyTrip::BatteryCritical));
            let _ = self.apply_trigger(Trigger::Halt(HaltReason::BatteryCritical), now);
        }
    }

    /// Link and command timeouts (only relevant while driving).
    fn check_deadlines(&mut self, now: Timestamp) {
        let RoverState::Active(kind) = self.state else {
            return;
        };
        if self.config.safety.require_heartbeat && self.link_deadline.is_expired(now) {
            self.emit(&RoverEvent::SafetyTripped(SafetyTrip::LinkTimeout));
            let _ = self.apply_trigger(Trigger::LinkLost, now);
        } else if kind == ModeKind::Manual && self.command_deadline.is_expired(now) {
            self.emit(&RoverEvent::SafetyTripped(SafetyTrip::CommandTimeout));
            let _ = self.apply_trigger(Trigger::CommandTimeout, now);
        }
    }

    /// One driving cycle in `Active`.
    fn drive(&mut self, now: Timestamp, elapsed: Duration) {
        let required = self
            .mode
            .as_ref()
            .map_or(SensorSet::NONE, |mode| mode.required_sensors());
        let snapshot = self.read_sensors(required);
        if self.sensor_errors > self.config.safety.max_consecutive_sensor_errors {
            tracing::error!(errors = self.sensor_errors, "repeated sensor failures");
            let _ = self.apply_trigger(Trigger::Halt(HaltReason::Fault), now);
            self.hold_safe(now);
            return;
        }

        let input = ModeInput {
            now,
            sensors: &snapshot,
            head: self.head.target(),
            operator: self.operator,
        };
        let Some(output) = self.mode.as_mut().map(|mode| mode.step(&input)) else {
            // Invariant: `Active` always has a mode. Stay safe if it is ever broken.
            self.hold_safe(now);
            return;
        };
        if let Some(pose) = output.head {
            self.head.request_mode(pose);
        }

        let wheels = self.governor.limit(output.wheels, elapsed);
        match self.ports.drivetrain.set_wheels(wheels) {
            Ok(()) => {
                self.applied = wheels;
                self.brake_pending = false;
            }
            Err(error) => {
                self.actuator_failure(&error, now);
                return;
            }
        }
        self.write_head(now);
    }

    /// Reads only the sensors the mode needs and tracks consecutive failures.
    fn read_sensors(&mut self, required: SensorSet) -> SensorSnapshot {
        let mut snapshot = SensorSnapshot::default();
        let mut failed = false;
        let mut note = |result: Result<(), PortError>| {
            if let Err(error) = result {
                tracing::warn!(%error, "sensor read failed");
                failed = true;
            }
        };
        if required.distance {
            note(self.ports.distance.measure().map(|d| {
                snapshot.distance = Some(d);
            }));
        }
        if required.line {
            note(self.ports.line.read().map(|r| snapshot.line = Some(r)));
        }
        if required.light {
            note(self.ports.light.read().map(|r| snapshot.light = Some(r)));
        }

        self.sensor_errors = if failed {
            self.sensor_errors.saturating_add(1)
        } else {
            0
        };
        if snapshot.distance.is_some() {
            self.last_sensors.distance = snapshot.distance;
        }
        if snapshot.line.is_some() {
            self.last_sensors.line = snapshot.line;
        }
        if snapshot.light.is_some() {
            self.last_sensors.light = snapshot.light;
        }
        snapshot
    }

    /// Writes the pending brake (Idle and Halted) and, in Idle, the operator head pose.
    fn hold_safe(&mut self, now: Timestamp) {
        if self.brake_pending {
            match self.ports.drivetrain.brake() {
                Ok(()) => {
                    self.brake_pending = false;
                    self.applied = WheelSpeeds::STOPPED;
                    self.governor.reset();
                }
                Err(error) => {
                    self.actuator_failure(&error, now);
                    return;
                }
            }
        }
        if self.state == RoverState::Idle {
            self.write_head(now);
        }
    }

    fn write_head(&mut self, now: Timestamp) {
        let Some(pose) = self.head.pending() else {
            return;
        };
        let result = self
            .ports
            .pan
            .set_angle(pose.pan)
            .and_then(|()| self.ports.tilt.set_angle(pose.tilt));
        match result {
            Ok(()) => self.head.mark_written(pose),
            Err(error) => self.actuator_failure(&error, now),
        }
    }

    /// Actuator error: `Halted(Fault)`, brake, and `cut_all()` if braking fails too.
    fn actuator_failure(&mut self, error: &PortError, now: Timestamp) {
        tracing::error!(%error, "actuator write failed");
        let _ = self.apply_trigger(Trigger::Halt(HaltReason::Fault), now);
        if let Err(brake_error) = self.ports.drivetrain.brake() {
            tracing::error!(error = %brake_error, "brake failed, cutting all actuators");
            if let Err(cut_error) = self.ports.emergency.cut_all() {
                tracing::error!(error = %cut_error, "emergency cut-off failed");
            }
            self.head.invalidate();
        }
        // Either braked or cut: do not hammer a failing bus every cycle.
        self.brake_pending = false;
        self.applied = WheelSpeeds::STOPPED;
        self.governor.reset();
    }

    fn publish_telemetry(&mut self, now: Timestamp) {
        if now < self.next_telemetry {
            return;
        }
        self.next_telemetry = now.saturating_add(self.config.control.telemetry_period);
        let telemetry = Telemetry {
            at: now,
            state: self.state,
            battery: self.battery_filter.median(),
            distance: self.last_sensors.distance,
            line: self.last_sensors.line,
            light: self.last_sensors.light,
            wheels: self.applied,
        };
        self.emit(&RoverEvent::Telemetry(telemetry));
    }

    /// Final actuator sequence; every error is logged, never propagated,
    /// because this also runs from `Drop`.
    fn finish_shutdown(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if let Err(error) = self.ports.drivetrain.brake() {
            tracing::error!(%error, "brake failed during shutdown, cutting all actuators");
            if let Err(cut_error) = self.ports.emergency.cut_all() {
                tracing::error!(error = %cut_error, "emergency cut-off failed");
            }
        }
        self.applied = WheelSpeeds::STOPPED;
        for servo in [&mut self.ports.pan, &mut self.ports.tilt] {
            if let Err(error) = servo.set_angle(Angle::CENTER) {
                tracing::warn!(%error, "could not center the head during shutdown");
            }
            if let Err(error) = servo.release() {
                tracing::warn!(%error, "could not release a servo during shutdown");
            }
        }
        self.head.invalidate();
    }
}

// Static assertion: the rover is built on the main thread and moved into the
// control thread (ADR 0003), so it must stay `Send`.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Rover>();
};

impl Drop for Rover {
    /// RAII safe stop: runs the shutdown sequence if it has not completed yet.
    fn drop(&mut self) {
        if !self.finished {
            self.shutdown();
        }
    }
}

impl std::fmt::Debug for Rover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rover")
            .field("state", &self.state)
            .field("applied", &self.applied)
            .field("head", &self.head)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests with small local fakes (`terrarover-sim` is reserved for
    //! the integration tests, ADR 0002).

    use super::*;
    use crate::command::RequestIds;
    use crate::ports::{LightReading, LineReading};
    use crate::units::{Distance, Speed, Voltage};
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Wheels(WheelSpeeds),
        Brake,
        Coast,
        Pan(Angle),
        Tilt(Angle),
        Release,
        CutAll,
    }

    #[derive(Default)]
    struct Shared {
        calls: Vec<Call>,
        fail_drivetrain: bool,
        fail_distance: bool,
        battery_mv: u32,
        now: Duration,
        events: Vec<RoverEvent>,
    }

    type Log = Arc<Mutex<Shared>>;

    struct FakeDrive(Log);
    impl Drivetrain for FakeDrive {
        fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError> {
            self.record(Call::Wheels(speeds))
        }
        fn brake(&mut self) -> Result<(), PortError> {
            self.record(Call::Brake)
        }
        fn coast(&mut self) -> Result<(), PortError> {
            self.record(Call::Coast)
        }
    }
    impl FakeDrive {
        fn record(&self, call: Call) -> Result<(), PortError> {
            let mut s = self.0.lock().unwrap();
            if s.fail_drivetrain {
                return Err(PortError::Unavailable { device: "fake" });
            }
            s.calls.push(call);
            Ok(())
        }
    }

    struct FakeServo(Log, bool);
    impl Servo for FakeServo {
        fn set_angle(&mut self, angle: Angle) -> Result<(), PortError> {
            let call = if self.1 {
                Call::Pan(angle)
            } else {
                Call::Tilt(angle)
            };
            self.0.lock().unwrap().calls.push(call);
            Ok(())
        }
        fn release(&mut self) -> Result<(), PortError> {
            self.0.lock().unwrap().calls.push(Call::Release);
            Ok(())
        }
    }

    struct FakeSensors(Log);
    impl DistanceSensor for FakeSensors {
        fn measure(&mut self) -> Result<Option<Distance>, PortError> {
            if self.0.lock().unwrap().fail_distance {
                return Err(PortError::Timeout {
                    device: "fake",
                    timeout: Duration::from_millis(20),
                });
            }
            Ok(None)
        }
        fn max_range(&self) -> Distance {
            Distance::from_cm(300)
        }
    }
    impl LineSensor for FakeSensors {
        fn read(&mut self) -> Result<LineReading, PortError> {
            Ok(LineReading::default())
        }
    }
    impl LightSensor for FakeSensors {
        fn read(&mut self) -> Result<LightReading, PortError> {
            Ok(LightReading::default())
        }
    }
    impl BatteryMonitor for FakeSensors {
        fn voltage(&mut self) -> Result<Voltage, PortError> {
            Ok(Voltage::from_millivolts(self.0.lock().unwrap().battery_mv))
        }
    }

    struct FakeEmergency(Log);
    impl EmergencyStop for FakeEmergency {
        fn cut_all(&self) -> Result<(), PortError> {
            self.0.lock().unwrap().calls.push(Call::CutAll);
            Ok(())
        }
    }

    struct FakeClock(Log);
    impl Clock for FakeClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_elapsed(self.0.lock().unwrap().now)
        }
    }

    struct Recorder(Log);
    impl RoverObserver for Recorder {
        fn on_event(&mut self, event: &RoverEvent) {
            self.0.lock().unwrap().events.push(event.clone());
        }
    }

    fn ports(log: &Log) -> RoverPorts {
        RoverPorts {
            drivetrain: Box::new(FakeDrive(Arc::clone(log))),
            pan: Box::new(FakeServo(Arc::clone(log), true)),
            tilt: Box::new(FakeServo(Arc::clone(log), false)),
            distance: Box::new(FakeSensors(Arc::clone(log))),
            line: Box::new(FakeSensors(Arc::clone(log))),
            light: Box::new(FakeSensors(Arc::clone(log))),
            battery: Box::new(FakeSensors(Arc::clone(log))),
            emergency: Arc::new(FakeEmergency(Arc::clone(log))),
            clock: Arc::new(FakeClock(Arc::clone(log))),
        }
    }

    fn rover() -> (Rover, Log) {
        let log: Log = Arc::new(Mutex::new(Shared {
            battery_mv: 7400,
            ..Shared::default()
        }));
        let mut rover = Rover::new(ports(&log), RoverConfig::default()).unwrap();
        rover.subscribe(Box::new(Recorder(Arc::clone(&log))));
        log.lock().unwrap().calls.clear();
        (rover, log)
    }

    fn advance(log: &Log, ms: u64) {
        log.lock().unwrap().now += Duration::from_millis(ms);
    }

    fn calls(log: &Log) -> Vec<Call> {
        log.lock().unwrap().calls.clone()
    }

    fn forward(ratio: f32) -> Command {
        Command::Drive(DriveCommand::Arcade {
            throttle: Speed::from_ratio_saturating(ratio),
            turn: Speed::ZERO,
        })
    }

    #[test]
    fn construction_brakes_and_centers() {
        let log: Log = Arc::default();
        let rover = Rover::new(ports(&log), RoverConfig::default()).unwrap();
        assert_eq!(rover.state(), RoverState::Idle);
        assert_eq!(
            calls(&log)[..3],
            [
                Call::Brake,
                Call::Pan(Angle::CENTER),
                Call::Tilt(Angle::CENTER)
            ]
        );
    }

    #[test]
    fn construction_reports_invalid_config_and_init_failure() {
        let log: Log = Arc::default();
        let mut config = RoverConfig::default();
        config.control.period = Duration::ZERO;
        assert!(matches!(
            Rover::new(ports(&log), config),
            Err(RoverError::InvalidConfig(_))
        ));
        log.lock().unwrap().fail_drivetrain = true;
        assert!(matches!(
            Rover::new(ports(&log), RoverConfig::default()),
            Err(RoverError::Init(_))
        ));
    }

    #[test]
    fn handle_command_never_writes() {
        let (mut rover, log) = rover();
        rover.handle_command(forward(0.5)).unwrap();
        rover
            .handle_command(Command::SetMode(ModeKind::LineFollowing))
            .unwrap();
        rover.handle_command(Command::EmergencyStop).unwrap();
        assert!(calls(&log).is_empty());
    }

    /// Correlation events published since construction.
    fn outcomes(log: &Log) -> Vec<RoverEvent> {
        log.lock()
            .unwrap()
            .events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    RoverEvent::CommandOutcome { .. } | RoverEvent::CommandRejected { .. }
                )
            })
            .cloned()
            .collect()
    }

    #[test]
    fn correlated_request_reports_its_outcome() {
        let (mut rover, log) = rover();
        let ids = RequestIds::new();
        let accepted = ids.next();
        let refused = ids.next();
        rover
            .handle_request(Request::correlated(accepted, Command::Stop))
            .unwrap();
        // Idle: nothing to resume.
        assert_eq!(
            rover.handle_request(Request::correlated(refused, Command::Resume)),
            Err(CommandRejected::NotAllowedInState)
        );
        assert_eq!(
            outcomes(&log),
            [
                RoverEvent::CommandOutcome {
                    id: accepted,
                    result: Ok(())
                },
                RoverEvent::CommandRejected {
                    command: Command::Resume,
                    reason: CommandRejected::NotAllowedInState
                },
                RoverEvent::CommandOutcome {
                    id: refused,
                    result: Err(CommandRejected::NotAllowedInState)
                },
            ]
        );
    }

    #[test]
    fn anonymous_request_reports_no_outcome() {
        let (mut rover, log) = rover();
        rover.handle_request(Command::Stop.into()).unwrap();
        assert!(outcomes(&log).is_empty());
    }

    #[test]
    fn drive_then_tick_writes_ramped_wheels() {
        let (mut rover, log) = rover();
        rover.handle_command(forward(0.5)).unwrap();
        assert_eq!(rover.state(), RoverState::Active(ModeKind::Manual));
        rover.tick();
        let first = Speed::from_ratio_saturating(0.1);
        assert!(calls(&log).contains(&Call::Wheels(WheelSpeeds::sides(first, first))));
    }

    #[test]
    fn rejected_command_emits_event() {
        let (mut rover, log) = rover();
        assert_eq!(
            rover.handle_command(Command::Resume),
            Err(CommandRejected::NotAllowedInState)
        );
        assert!(log.lock().unwrap().events.iter().any(|e| matches!(
            e,
            RoverEvent::CommandRejected {
                command: Command::Resume,
                reason: CommandRejected::NotAllowedInState
            }
        )));
    }

    #[test]
    fn head_is_busy_in_obstacle_avoidance() {
        let (mut rover, _log) = rover();
        rover
            .handle_command(Command::SetMode(ModeKind::ObstacleAvoidance))
            .unwrap();
        assert_eq!(
            rover.handle_command(Command::PointHead(HeadPose::CENTER)),
            Err(CommandRejected::HeadBusy)
        );
        rover
            .handle_command(Command::SetMode(ModeKind::Manual))
            .unwrap();
        rover
            .handle_command(Command::PointHead(HeadPose::CENTER))
            .unwrap();
    }

    #[test]
    fn indicator_commands_become_events() {
        let (mut rover, log) = rover();
        rover.handle_command(Command::SetBuzzer(true)).unwrap();
        assert!(
            log.lock()
                .unwrap()
                .events
                .contains(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
                    true
                )))
        );
    }

    #[test]
    fn actuator_failure_halts_and_cuts_all() {
        let (mut rover, log) = rover();
        rover.handle_command(forward(0.5)).unwrap();
        log.lock().unwrap().fail_drivetrain = true;
        rover.tick();
        assert_eq!(rover.state(), RoverState::Halted(HaltReason::Fault));
        assert!(calls(&log).contains(&Call::CutAll));
        // Resume needs a successful test brake.
        assert_eq!(
            rover.handle_command(Command::Resume),
            Err(CommandRejected::HaltCauseActive)
        );
        log.lock().unwrap().fail_drivetrain = false;
        rover.handle_command(Command::Resume).unwrap();
        assert_eq!(rover.state(), RoverState::Idle);
    }

    #[test]
    fn repeated_sensor_failures_halt() {
        let (mut rover, log) = rover();
        rover
            .handle_command(Command::SetMode(ModeKind::ObstacleAvoidance))
            .unwrap();
        log.lock().unwrap().fail_distance = true;
        for _ in 0..3 {
            advance(&log, 50);
            rover.tick();
            assert_eq!(
                rover.state(),
                RoverState::Active(ModeKind::ObstacleAvoidance)
            );
        }
        advance(&log, 50);
        rover.tick();
        assert_eq!(rover.state(), RoverState::Halted(HaltReason::Fault));
    }

    #[test]
    fn watchdog_trip_halts_without_writing() {
        let (mut rover, log) = rover();
        rover.handle_command(forward(0.5)).unwrap();
        rover.tick();
        log.lock().unwrap().calls.clear();
        rover.handle_command(Command::WatchdogTripped).unwrap();
        advance(&log, 50);
        rover.tick();
        assert_eq!(rover.state(), RoverState::Halted(HaltReason::LoopStalled));
        assert!(calls(&log).is_empty());
    }

    #[test]
    fn shutdown_sequence_finishes_once() {
        let (mut rover, log) = rover();
        rover.handle_command(Command::Shutdown).unwrap();
        assert!(calls(&log).is_empty());
        let status = rover.tick();
        assert!(status.finished);
        assert_eq!(status.state, RoverState::ShuttingDown);
        assert_eq!(
            calls(&log),
            [
                Call::Brake,
                Call::Pan(Angle::CENTER),
                Call::Release,
                Call::Tilt(Angle::CENTER),
                Call::Release
            ]
        );
        rover.shutdown();
        drop(rover);
        assert_eq!(calls(&log).len(), 5, "idempotent, Drop does nothing more");
    }

    #[test]
    fn drop_brakes() {
        let (rover, log) = rover();
        drop(rover);
        assert_eq!(calls(&log).first(), Some(&Call::Brake));
        assert!(log.lock().unwrap().events.iter().any(|e| matches!(
            e,
            RoverEvent::StateChanged {
                to: RoverState::ShuttingDown,
                ..
            }
        )));
    }

    #[test]
    fn manual_command_timeout() {
        let (mut rover, log) = rover();
        rover.handle_command(forward(0.5)).unwrap();
        // Derived from the default (5 s) so that the test follows it.
        let timeout_ms = u64::try_from(RoverConfig::default().safety.command_timeout.as_millis())
            .expect("the default timeout fits in u64 milliseconds");
        advance(&log, timeout_ms);
        rover.tick();
        assert_eq!(rover.state(), RoverState::Active(ModeKind::Manual));
        advance(&log, 1);
        rover.tick();
        assert_eq!(rover.state(), RoverState::Idle);
        assert_eq!(calls(&log).last(), Some(&Call::Brake));
    }

    #[test]
    fn link_timeout_when_heartbeat_required() {
        let log: Log = Arc::new(Mutex::new(Shared {
            battery_mv: 7400,
            ..Shared::default()
        }));
        let mut config = RoverConfig::default();
        config.safety.require_heartbeat = true;
        let mut rover = Rover::new(ports(&log), config).unwrap();
        rover
            .handle_command(Command::SetMode(ModeKind::LineFollowing))
            .unwrap();
        for _ in 0..20 {
            advance(&log, 100);
            rover.handle_command(Command::Heartbeat).unwrap();
            rover.tick();
        }
        assert_eq!(rover.state(), RoverState::Active(ModeKind::LineFollowing));
        advance(&log, 2001);
        rover.tick();
        assert_eq!(rover.state(), RoverState::Idle);
    }
}
