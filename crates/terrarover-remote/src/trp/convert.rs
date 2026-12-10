//! Conversions between the TRP wire types and the core types (ADR 0015 § 4).
//!
//! The boundary of the hexagon for the browser client: the wire types
//! (`terrarover_trp::wire`) never reach the core, and the core types never
//! reach the network. Wire values are already range-checked at decoding;
//! core values the negotiated protocol version cannot express become the
//! `Other` variants (see the compatibility rules of `terrarover_trp::wire`).

use terrarover_core::command::{Command, CommandRejected, DriveCommand, HeadPose, ModeKind};
use terrarover_core::event::{SafetyTrip, Telemetry};
use terrarover_core::ports::{LineReading, WheelSpeeds};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_core::units::{Angle, Rgb, Speed};
use terrarover_trp::wire::{
    ClientMessage, HaltCause, HeadDegrees, Line, Mode, Permille, Range, Rejection, State,
    Telemetry as WireTelemetry, Trip,
};

/// Core power from thousandths of full power (already within ±1000).
fn speed(value: Permille) -> Speed {
    Speed::from_ratio_saturating(f32::from(value.get()) / 1000.0)
}

/// Thousandths of full power from a core power (always within ±1.0).
fn permille(value: Speed) -> Permille {
    // `Speed` is clamped to ±1.0, so the rounded value is within ±1000.
    #[expect(clippy::cast_possible_truncation, reason = "bounded to ±1000 above")]
    let rounded = (value.ratio() * 1000.0).round() as i16;
    Permille::try_from(rounded).unwrap_or(Permille::ZERO)
}

/// Core angle from whole degrees (always finite).
fn angle(value: HeadDegrees) -> Angle {
    Angle::from_degrees(f32::from(value.get())).unwrap_or(Angle::CENTER)
}

const fn mode_kind(mode: Mode) -> ModeKind {
    match mode {
        Mode::Manual => ModeKind::Manual,
        Mode::ObstacleAvoidance => ModeKind::ObstacleAvoidance,
        Mode::LineFollowing => ModeKind::LineFollowing,
        Mode::LightFollowing => ModeKind::LightFollowing,
    }
}

/// Wire mode of a core mode; `None` for a mode the protocol does not know.
fn wire_mode(mode: ModeKind) -> Option<Mode> {
    match mode {
        ModeKind::Manual => Some(Mode::Manual),
        ModeKind::ObstacleAvoidance => Some(Mode::ObstacleAvoidance),
        ModeKind::LineFollowing => Some(Mode::LineFollowing),
        ModeKind::LightFollowing => Some(Mode::LightFollowing),
        // Core enums are `#[non_exhaustive]`: a newer value has no wire form.
        _ => None,
    }
}

/// The core command of a client message; `None` for session messages
/// (`Hello`, `Subscribe`, `Ping`, `Goodbye`), handled by the session itself.
pub(crate) fn command(message: &ClientMessage) -> Option<Command> {
    Some(match *message {
        ClientMessage::Drive { throttle, turn } => Command::Drive(DriveCommand::Arcade {
            throttle: speed(throttle),
            turn: speed(turn),
        }),
        ClientMessage::Wheels { left, right } => Command::Drive(DriveCommand::Wheels(
            WheelSpeeds::sides(speed(left), speed(right)),
        )),
        ClientMessage::Stop => Command::Stop,
        ClientMessage::SetMode(mode) => Command::SetMode(mode_kind(mode)),
        ClientMessage::PointHead { pan, tilt } => Command::PointHead(HeadPose {
            pan: angle(pan),
            tilt: angle(tilt),
        }),
        ClientMessage::SetBuzzer(on) => Command::SetBuzzer(on),
        ClientMessage::SetLeds(color) => {
            Command::SetLeds(Rgb::new(color.red, color.green, color.blue))
        }
        ClientMessage::EmergencyStop => Command::EmergencyStop,
        ClientMessage::Resume => Command::Resume,
        ClientMessage::Hello(_)
        | ClientMessage::Subscribe { .. }
        | ClientMessage::Ping { .. }
        | ClientMessage::Goodbye => return None,
    })
}

/// Whether a drive order asks for motion (non-zero power); a zero order is a
/// release of the controls and disarms the dead-man timer.
pub(crate) fn is_motion(message: &ClientMessage) -> bool {
    match *message {
        ClientMessage::Drive { throttle, turn } => throttle.get() != 0 || turn.get() != 0,
        ClientMessage::Wheels { left, right } => left.get() != 0 || right.get() != 0,
        _ => false,
    }
}

/// Wire state of a core state.
pub(crate) fn state(state: RoverState) -> State {
    match state {
        RoverState::Booting => State::Booting,
        RoverState::Idle => State::Idle,
        RoverState::Active(mode) => wire_mode(mode).map_or(State::Other, State::Active),
        RoverState::Halted(reason) => State::Halted(halt_cause(reason)),
        RoverState::ShuttingDown => State::ShuttingDown,
        // Core enums are `#[non_exhaustive]`: a newer value is `Other`.
        _ => State::Other,
    }
}

fn halt_cause(reason: HaltReason) -> HaltCause {
    match reason {
        HaltReason::EmergencyStop => HaltCause::EmergencyStop,
        HaltReason::Fault => HaltCause::Fault,
        HaltReason::BatteryCritical => HaltCause::BatteryCritical,
        HaltReason::LoopStalled => HaltCause::LoopStalled,
        // Core enums are `#[non_exhaustive]`: a newer value is `Other`.
        _ => HaltCause::Other,
    }
}

/// Wire rejection of a core refusal.
pub(crate) fn rejection(reason: CommandRejected) -> Rejection {
    match reason {
        CommandRejected::NotAllowedInState => Rejection::NotAllowedInState,
        CommandRejected::HeadBusy => Rejection::HeadBusy,
        CommandRejected::HaltCauseActive => Rejection::HaltCauseActive,
        // Core enums are `#[non_exhaustive]`: a newer value is `Other`.
        _ => Rejection::Other,
    }
}

/// Wire trip of a core safety trip.
pub(crate) fn trip(trip: SafetyTrip) -> Trip {
    match trip {
        SafetyTrip::CommandTimeout => Trip::CommandTimeout,
        SafetyTrip::LinkTimeout => Trip::LinkTimeout,
        SafetyTrip::LoopStalled => Trip::LoopStalled,
        SafetyTrip::BatteryCritical => Trip::BatteryCritical,
        // Core enums are `#[non_exhaustive]`: a newer value is `Other`.
        _ => Trip::Other,
    }
}

/// Millivolts saturated to the wire `u16` (65.5 V, far above any pack).
fn millivolts(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Wire battery voltage.
pub(crate) fn battery_mv(voltage: terrarover_core::units::Voltage) -> u16 {
    millivolts(voltage.as_millivolts())
}

/// Wire telemetry of a core telemetry record.
pub(crate) fn telemetry(record: &Telemetry) -> WireTelemetry {
    let range = match record.distance {
        None => Range::Unknown,
        Some(None) => Range::NoEcho,
        // Saturated: 65 m is far beyond the range finder (4 m).
        Some(Some(distance)) => {
            Range::Millimetres(u16::try_from(distance.as_mm()).unwrap_or(u16::MAX))
        }
    };
    let line = record.line.map(
        |LineReading {
             left,
             center,
             right,
         }| Line {
            left,
            center,
            right,
        },
    );
    WireTelemetry {
        state: state(record.state),
        battery_mv: record.battery.map(battery_mv),
        range,
        line,
        // Both wheels of a side get the same power (`WheelSpeeds::sides`).
        left: permille(record.wheels.front_left),
        right: permille(record.wheels.front_right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarover_core::units::{Distance, Timestamp, Voltage};

    fn power(value: i16) -> Permille {
        Permille::try_from(value).unwrap()
    }

    #[test]
    fn drive_orders_become_core_speeds() {
        let message = ClientMessage::Drive {
            throttle: power(500),
            turn: power(-1000),
        };
        let Some(Command::Drive(DriveCommand::Arcade { throttle, turn })) = command(&message)
        else {
            panic!("not an arcade drive");
        };
        assert!((throttle.ratio() - 0.5).abs() < 1e-6);
        assert!((turn.ratio() + 1.0).abs() < 1e-6);
        assert!(is_motion(&message));
        assert!(!is_motion(&ClientMessage::Wheels {
            left: Permille::ZERO,
            right: Permille::ZERO
        }));
    }

    #[test]
    fn session_messages_are_not_commands() {
        assert_eq!(command(&ClientMessage::Ping { client_ms: 3 }), None);
        assert_eq!(command(&ClientMessage::Goodbye), None);
        assert_eq!(command(&ClientMessage::Stop), Some(Command::Stop));
        assert_eq!(
            command(&ClientMessage::SetMode(Mode::LineFollowing)),
            Some(Command::SetMode(ModeKind::LineFollowing))
        );
    }

    #[test]
    fn telemetry_is_converted_and_saturated() {
        let record = Telemetry {
            at: Timestamp::from_elapsed(std::time::Duration::ZERO),
            state: RoverState::Active(ModeKind::Manual),
            battery: Some(Voltage::from_millivolts(7_400)),
            distance: Some(Some(Distance::from_mm(100_000))),
            line: Some(LineReading {
                left: true,
                center: false,
                right: true,
            }),
            light: None,
            wheels: WheelSpeeds::sides(Speed::from_ratio_saturating(0.25), Speed::FULL_BACKWARD),
        };
        let wire = telemetry(&record);
        assert_eq!(wire.state, State::Active(Mode::Manual));
        assert_eq!(wire.battery_mv, Some(7_400));
        assert_eq!(wire.range, Range::Millimetres(u16::MAX));
        assert_eq!(wire.left.get(), 250);
        assert_eq!(wire.right.get(), -1000);
        assert!(wire.line.is_some_and(|line| line.left && !line.center));
    }

    #[test]
    fn states_and_reasons_map_one_to_one() {
        assert_eq!(
            state(RoverState::Halted(HaltReason::LoopStalled)),
            State::Halted(HaltCause::LoopStalled)
        );
        assert_eq!(rejection(CommandRejected::HeadBusy), Rejection::HeadBusy);
        assert_eq!(trip(SafetyTrip::LinkTimeout), Trip::LinkTimeout);
    }
}
