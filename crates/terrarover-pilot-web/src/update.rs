//! What the page displays, as JSON (`JSON.parse` on the JavaScript side).
//!
//! The wire types stay in Rust: the page receives flat records with stable
//! kebab-case names (`"idle"`, `"active:line-following"`,
//! `"halted:emergency-stop"`), which it translates into French text. A
//! dedicated view keeps the page independent from the encoding of the wire
//! types.

use serde::Serialize;
use terrarover_trp::wire::{
    GoodbyeReason, HaltCause, Mode, Range, Refusal, Rejection, State, Telemetry, Timing, Trip,
};

/// Discrete order sent by the page, remembered to label its acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrderKind {
    /// `Stop`.
    Stop,
    /// `SetMode`.
    SetMode,
    /// `PointHead`.
    PointHead,
    /// `SetBuzzer`.
    SetBuzzer,
    /// `SetLeds`.
    SetLeds,
    /// `EmergencyStop`.
    EmergencyStop,
    /// `Resume`.
    Resume,
}

/// One thing for the page to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Update {
    /// The session is open.
    Opened {
        /// Negotiated protocol version.
        version: u16,
        /// Timing announced by the rover.
        ping_period_ms: u16,
        /// Silence after which the link is lost.
        link_timeout_ms: u16,
        /// Dead-man delay of the rover.
        drive_refresh_ms: u16,
    },
    /// First-level acknowledgement (adapter).
    Ack {
        /// Frame number of the order.
        seq: u32,
        /// Order, if still remembered.
        order: Option<OrderKind>,
        /// `None`: queued; otherwise why the adapter refused it.
        refusal: Option<&'static str>,
    },
    /// Second-level acknowledgement (state machine of the rover).
    Outcome {
        /// Frame number of the order.
        seq: u32,
        /// Order, if still remembered.
        order: Option<OrderKind>,
        /// `None`: accepted; otherwise why the rover rejected it.
        rejection: Option<&'static str>,
    },
    /// Heartbeat answer.
    Pong {
        /// Round-trip time in milliseconds.
        rtt_ms: u32,
        /// State of the rover (see [`state_label`]).
        state: String,
    },
    /// State transition.
    StateChanged {
        /// Previous state.
        from: String,
        /// New state.
        to: String,
    },
    /// Periodic telemetry.
    Telemetry {
        /// State of the rover.
        state: String,
        /// Battery voltage in millivolts, if known.
        battery_mv: Option<u16>,
        /// `"unknown"`, `"no-echo"` or `"measured"`.
        range: &'static str,
        /// Distance in millimetres when measured.
        range_mm: Option<u16>,
        /// Line sensors (left, center, right), if read.
        line: Option<[bool; 3]>,
        /// Left power, thousandths.
        left: i16,
        /// Right power, thousandths.
        right: i16,
    },
    /// A safety rule of the rover intervened.
    SafetyTripped {
        /// Rule name.
        trip: &'static str,
    },
    /// Battery under the warning threshold.
    BatteryLow {
        /// Voltage in millivolts.
        battery_mv: u16,
    },
    /// The rover ended or refused the session.
    Closed {
        /// Reason given by the rover.
        reason: &'static str,
    },
    /// The rover has been silent for longer than the link timeout.
    LinkLost,
    /// The session failed (wrong key, protocol error, opening too slow).
    Failed {
        /// Description, in English (logged by the page).
        error: String,
    },
}

impl Update {
    /// `Opened` from the negotiated version and timing.
    #[must_use]
    pub const fn opened(version: u16, timing: &Timing) -> Self {
        Self::Opened {
            version,
            ping_period_ms: timing.ping_period_ms,
            link_timeout_ms: timing.link_timeout_ms,
            drive_refresh_ms: timing.drive_refresh_ms,
        }
    }

    /// `Telemetry` view of the wire record.
    #[must_use]
    pub fn telemetry(telemetry: &Telemetry) -> Self {
        let (range, range_mm) = match telemetry.range {
            Range::Unknown => ("unknown", None),
            Range::NoEcho => ("no-echo", None),
            Range::Millimetres(mm) => ("measured", Some(mm)),
        };
        Self::Telemetry {
            state: state_label(telemetry.state),
            battery_mv: telemetry.battery_mv,
            range,
            range_mm,
            line: telemetry
                .line
                .map(|line| [line.left, line.center, line.right]),
            left: telemetry.left.get(),
            right: telemetry.right.get(),
        }
    }
}

/// Stable name of a mode, also accepted by [`mode_from_label`].
#[must_use]
pub const fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Manual => "manual",
        Mode::ObstacleAvoidance => "obstacle-avoidance",
        Mode::LineFollowing => "line-following",
        Mode::LightFollowing => "light-following",
    }
}

/// Mode named by the page, if known.
#[must_use]
pub fn mode_from_label(label: &str) -> Option<Mode> {
    [
        Mode::Manual,
        Mode::ObstacleAvoidance,
        Mode::LineFollowing,
        Mode::LightFollowing,
    ]
    .into_iter()
    .find(|mode| mode_label(*mode) == label)
}

/// Stable name of a halt cause.
const fn halt_label(cause: HaltCause) -> &'static str {
    match cause {
        HaltCause::EmergencyStop => "emergency-stop",
        HaltCause::Fault => "fault",
        HaltCause::BatteryCritical => "battery-critical",
        HaltCause::LoopStalled => "loop-stalled",
        HaltCause::Other => "other",
    }
}

/// Stable name of a state: `"idle"`, `"active:<mode>"`, `"halted:<cause>"`…
#[must_use]
pub fn state_label(state: State) -> String {
    match state {
        State::Booting => "booting".to_owned(),
        State::Idle => "idle".to_owned(),
        State::Active(mode) => format!("active:{}", mode_label(mode)),
        State::Halted(cause) => format!("halted:{}", halt_label(cause)),
        State::ShuttingDown => "shutting-down".to_owned(),
        State::Other => "other".to_owned(),
    }
}

/// Stable name of an adapter refusal.
#[must_use]
pub const fn refusal_label(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::QueueFull => "queue-full",
        Refusal::InvalidValue => "invalid-value",
        Refusal::Unsupported => "unsupported",
    }
}

/// Stable name of a state-machine rejection.
#[must_use]
pub const fn rejection_label(rejection: Rejection) -> &'static str {
    match rejection {
        Rejection::NotAllowedInState => "not-allowed-in-state",
        Rejection::HeadBusy => "head-busy",
        Rejection::HaltCauseActive => "halt-cause-active",
        Rejection::Other => "other",
    }
}

/// Stable name of a safety rule.
#[must_use]
pub const fn trip_label(trip: Trip) -> &'static str {
    match trip {
        Trip::CommandTimeout => "command-timeout",
        Trip::LinkTimeout => "link-timeout",
        Trip::LoopStalled => "loop-stalled",
        Trip::BatteryCritical => "battery-critical",
        Trip::Other => "other",
    }
}

/// Stable name of a goodbye reason.
#[must_use]
pub const fn goodbye_label(reason: GoodbyeReason) -> &'static str {
    match reason {
        GoodbyeReason::UnsupportedVersion => "unsupported-version",
        GoodbyeReason::Busy => "busy",
        GoodbyeReason::Replaced => "replaced",
        GoodbyeReason::LinkTimeout => "link-timeout",
        GoodbyeReason::ProtocolError => "protocol-error",
        GoodbyeReason::Shutdown => "shutdown",
        GoodbyeReason::ClientRequest => "client-request",
    }
}

/// Serializes updates as a JSON array for the page.
#[must_use]
pub fn to_json(updates: &[Update]) -> String {
    // Cannot fail: only strings, integers, booleans and options, no map
    // with non-string keys. The fallback keeps the page alive regardless.
    serde_json::to_string(updates).unwrap_or_else(|_| "[]".to_owned())
}

#[cfg(test)]
mod tests {
    use terrarover_trp::wire::{Line, Permille};

    use super::*;

    #[test]
    fn labels_are_stable() {
        assert_eq!(state_label(State::Idle), "idle");
        assert_eq!(
            state_label(State::Active(Mode::LineFollowing)),
            "active:line-following"
        );
        assert_eq!(
            state_label(State::Halted(HaltCause::EmergencyStop)),
            "halted:emergency-stop"
        );
        for mode in [
            Mode::Manual,
            Mode::ObstacleAvoidance,
            Mode::LineFollowing,
            Mode::LightFollowing,
        ] {
            assert_eq!(mode_from_label(mode_label(mode)), Some(mode));
        }
        assert_eq!(mode_from_label("warp"), None);
    }

    #[test]
    fn updates_serialize_as_flat_records() {
        let telemetry = Telemetry {
            state: State::Active(Mode::Manual),
            battery_mv: Some(7_400),
            range: Range::Millimetres(250),
            line: Some(Line {
                left: true,
                center: false,
                right: false,
            }),
            left: Permille::try_from(500).unwrap(),
            right: Permille::try_from(-500).unwrap(),
        };
        let json = to_json(&[
            Update::telemetry(&telemetry),
            Update::LinkLost,
            Update::Ack {
                seq: 3,
                order: Some(OrderKind::EmergencyStop),
                refusal: None,
            },
        ]);
        assert_eq!(
            json,
            "[{\"kind\":\"telemetry\",\"state\":\"active:manual\",\"battery_mv\":7400,\
             \"range\":\"measured\",\"range_mm\":250,\"line\":[true,false,false],\
             \"left\":500,\"right\":-500},\
             {\"kind\":\"link-lost\"},\
             {\"kind\":\"ack\",\"seq\":3,\"order\":\"emergency-stop\",\"refusal\":null}]"
        );
    }
}
