//! Outbound notifications of the rover.
//!
//! Observer pattern (`docs/design-patterns.md` § 6): the
//! [`Rover`](crate::rover::Rover) facade publishes [`RoverEvent`]s to every
//! [`RoverObserver`] registered with `subscribe`, without knowing who they
//! are (log, network relay, indicators, test recorder).

mod indicator;

pub use indicator::{IndicatorObserver, IndicatorPorts};

use crate::command::{Command, CommandRejected, RequestId};
use crate::ports::{LightReading, LineReading, WheelSpeeds};
use crate::state::RoverState;
use crate::units::{Distance, Rgb, Timestamp, Voltage};

/// Reason for a safety intervention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SafetyTrip {
    /// No fresh drive command within the manual command timeout.
    CommandTimeout,
    /// No command or heartbeat within the link timeout.
    LinkTimeout,
    /// The control loop missed its heartbeat (reported once
    /// [`Command::WatchdogTripped`] is processed).
    LoopStalled,
    /// Filtered battery voltage under the critical threshold.
    BatteryCritical,
}

/// Periodic snapshot for operators and logs.
#[derive(Debug, Clone, PartialEq)]
pub struct Telemetry {
    /// Time of the snapshot.
    pub at: Timestamp,
    /// Current state.
    pub state: RoverState,
    /// Filtered battery voltage, if known.
    pub battery: Option<Voltage>,
    /// Last distance measured, if any (`Some(None)`: measured, no echo).
    pub distance: Option<Option<Distance>>,
    /// Last line reading, if any.
    pub line: Option<LineReading>,
    /// Last light reading, if any.
    pub light: Option<LightReading>,
    /// Wheel powers actually applied.
    pub wheels: WheelSpeeds,
}

/// Something noteworthy that happened inside the rover.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RoverEvent {
    /// The state machine changed state.
    StateChanged {
        /// Previous state.
        from: RoverState,
        /// New state.
        to: RoverState,
        /// Time of the transition.
        at: Timestamp,
    },
    /// Periodic telemetry (throttled by configuration).
    Telemetry(Telemetry),
    /// Filtered battery voltage under the warning threshold.
    BatteryLow(Voltage),
    /// A command was refused.
    CommandRejected {
        /// The refused command.
        command: Command,
        /// Why it was refused.
        reason: CommandRejected,
    },
    /// Outcome of a [`Request`](crate::command::Request) that carried an
    /// identifier (ADR 0016). Published after [`RoverEvent::CommandRejected`]
    /// when the request was refused. For indicator commands, `Ok` means
    /// "relayed to the indicator observer", not "applied" (ADR 0012).
    CommandOutcome {
        /// Identifier of the request.
        id: RequestId,
        /// Result of the state machine.
        result: Result<(), CommandRejected>,
    },
    /// A safety rule intervened.
    SafetyTripped(SafetyTrip),
    /// The operator asked for an indicator change; handled by the indicator observer.
    IndicatorRequested(IndicatorRequest),
}

/// Operator request for an indicator, forwarded unchanged to observers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum IndicatorRequest {
    /// Buzzer on (`true`) or off (`false`).
    Buzzer(bool),
    /// Every LED set to this color.
    Leds(Rgb),
}

/// Receives rover events (Observer pattern).
///
/// Called synchronously from the control loop: implementations must return
/// quickly and never block (forward to a bounded channel with `try_send` if needed).
pub trait RoverObserver: Send {
    /// Handles one event.
    fn on_event(&mut self, event: &RoverEvent);
}
