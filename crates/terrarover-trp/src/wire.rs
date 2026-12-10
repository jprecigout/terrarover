//! Wire types of the protocol (ADR 0015 § 4).
//!
//! These types are **distinct** from the core types: the core may evolve
//! without breaking the protocol, and the browser does not compile the core.
//! The rover adapter converts them at the boundary.
//!
//! Compatibility rules (postcard is not self-describing):
//! - enum variants are only ever **appended**, never reordered or removed, so
//!   that the encoding of the existing ones never changes;
//! - an appended variant is still unknown to an older peer, which fails to
//!   decode it and closes the session: a sender may only **emit** it when the
//!   negotiated version (`Session::version`) knows it;
//! - struct fields are never added, removed or reordered: any such change is a
//!   new protocol version, negotiated with [`VersionRange`].
//!
//! The `Other` variants (rejection, halt cause, state, trip) are emitted by
//! the rover adapter for a core value that has no equivalent in the
//! negotiated version; a peer never receives a variant it does not know.
//!
//! Out-of-range values are refused at decoding time, never saturated (same
//! rule as the Freenove adapter): every bounded number is a newtype whose
//! `TryFrom` is the only way in, and serde uses it.

use serde::{Deserialize, Serialize};

/// Protocol version implemented by this crate.
pub const PROTOCOL_VERSION: u16 = 1;

/// Inclusive range of protocol versions a peer supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "(u16, u16)", into = "(u16, u16)")]
pub struct VersionRange {
    min: u16,
    max: u16,
}

impl VersionRange {
    /// The versions supported by this crate (`PROTOCOL_VERSION` only).
    pub const CURRENT: Self = Self {
        min: PROTOCOL_VERSION,
        max: PROTOCOL_VERSION,
    };

    /// Creates a range; `None` if `min > max`.
    #[must_use]
    pub const fn new(min: u16, max: u16) -> Option<Self> {
        if min <= max {
            Some(Self { min, max })
        } else {
            None
        }
    }

    /// Lowest supported version.
    #[must_use]
    pub const fn min(self) -> u16 {
        self.min
    }

    /// Highest supported version.
    #[must_use]
    pub const fn max(self) -> u16 {
        self.max
    }

    /// Highest version supported by both ranges, if any.
    #[must_use]
    pub fn negotiate(self, other: Self) -> Option<u16> {
        let high = self.max.min(other.max);
        let low = self.min.max(other.min);
        (low <= high).then_some(high)
    }
}

impl TryFrom<(u16, u16)> for VersionRange {
    type Error = &'static str;

    fn try_from((min, max): (u16, u16)) -> Result<Self, Self::Error> {
        Self::new(min, max).ok_or("version range with min > max")
    }
}

impl From<VersionRange> for (u16, u16) {
    fn from(range: VersionRange) -> Self {
        (range.min, range.max)
    }
}

/// Defines an `i16` newtype restricted to `-$limit..=$limit`.
macro_rules! bounded_i16 {
    ($(#[$meta:meta])* $name:ident, $limit:expr, $what:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
        #[derive(Serialize, Deserialize)]
        #[serde(try_from = "i16", into = "i16")]
        pub struct $name(i16);

        impl $name {
            /// Largest magnitude accepted.
            pub const LIMIT: i16 = $limit;
            /// Zero.
            pub const ZERO: Self = Self(0);

            /// Raw value.
            #[must_use]
            pub const fn get(self) -> i16 {
                self.0
            }
        }

        impl TryFrom<i16> for $name {
            type Error = &'static str;

            fn try_from(value: i16) -> Result<Self, Self::Error> {
                if (-Self::LIMIT..=Self::LIMIT).contains(&value) {
                    Ok(Self(value))
                } else {
                    Err(concat!($what, " out of range"))
                }
            }
        }

        impl From<$name> for i16 {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

bounded_i16!(
    /// Signed power in thousandths of full power, `-1000..=1000` (Newtype).
    ///
    /// Integer rather than `f32`: exact on the wire, two bytes, and no NaN
    /// to reject. The adapter converts it to the core `Speed`.
    Permille,
    1000,
    "power"
);

bounded_i16!(
    /// Head angle in degrees from the mounting center, `-90..=90`
    /// (positive = left for pan, up for tilt), like the core `Angle`.
    /// The rover still applies its own software limits (`rover.head`).
    HeadDegrees,
    90,
    "head angle"
);

/// Driving mode, as on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Mode {
    /// Operator drives directly.
    Manual,
    /// Obstacle avoidance with the range finder.
    ObstacleAvoidance,
    /// Line following.
    LineFollowing,
    /// Light following.
    LightFollowing,
}

/// LED color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rgb {
    /// Red, 0–255.
    pub red: u8,
    /// Green, 0–255.
    pub green: u8,
    /// Blue, 0–255.
    pub blue: u8,
}

/// What a session carries, chosen by the client in [`Hello`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Channel {
    /// Commands, acknowledgements, heartbeat and events (`/trp/control`).
    Control,
    /// Video images only (`/trp/video`).
    Video,
}

/// First message of the client, in the first Noise transport message: the
/// rover only knows that the client holds the pre-shared key once it has
/// decrypted it (ADR 0015 § 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hello {
    /// Versions the client supports.
    pub versions: VersionRange,
    /// Session kind.
    pub channel: Channel,
    /// Replace the current session of the same channel instead of being
    /// refused with [`GoodbyeReason::Busy`] (ADR 0015 § 7).
    pub takeover: bool,
}

/// Message from the browser to the rover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Opening message (only valid first).
    Hello(Hello),
    /// Arcade drive, repeated at 10 Hz while held (dead-man, ADR 0015 § 5).
    Drive {
        /// Forward (positive) or backward power.
        throttle: Permille,
        /// Counter-clockwise (positive) or clockwise rotation power.
        turn: Permille,
    },
    /// Direct power per side, repeated like [`ClientMessage::Drive`].
    Wheels {
        /// Left side power.
        left: Permille,
        /// Right side power.
        right: Permille,
    },
    /// Stop driving and return to idle.
    Stop,
    /// Switch mode.
    SetMode(Mode),
    /// Orient the head.
    PointHead {
        /// Horizontal angle.
        pan: HeadDegrees,
        /// Vertical angle.
        tilt: HeadDegrees,
    },
    /// Buzzer on or off.
    SetBuzzer(bool),
    /// Every LED to one color.
    SetLeds(Rgb),
    /// Halt everything until [`ClientMessage::Resume`].
    EmergencyStop,
    /// Leave the halted state if its cause has cleared.
    Resume,
    /// Choose whether periodic telemetry is sent (state changes, safety
    /// trips and outcomes are always sent).
    Subscribe {
        /// Periodic telemetry wanted.
        telemetry: bool,
    },
    /// Heartbeat (every 200 ms); answered by [`ServerMessage::Pong`].
    Ping {
        /// Client clock in milliseconds, echoed back for the round-trip time.
        client_ms: u32,
    },
    /// Orderly end of the session.
    Goodbye,
}

impl ClientMessage {
    /// Whether this message is a discrete order that gets an
    /// [`ServerMessage::Ack`] and an [`ServerMessage::Outcome`] (ADR 0015 § 6).
    /// Drive orders form a stream and are not acknowledged.
    #[must_use]
    pub const fn is_acknowledged(&self) -> bool {
        matches!(
            self,
            Self::Stop
                | Self::SetMode(_)
                | Self::PointHead { .. }
                | Self::SetBuzzer(_)
                | Self::SetLeds(_)
                | Self::EmergencyStop
                | Self::Resume
        )
    }
}

/// Timing announced by the rover in [`Welcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Timing {
    /// Period at which the client sends [`ClientMessage::Ping`] (ms).
    pub ping_period_ms: u16,
    /// Silence after which the rover declares the link lost (ms).
    pub link_timeout_ms: u16,
    /// Largest gap between two drive orders before the dead-man stop (ms).
    pub drive_refresh_ms: u16,
}

impl Default for Timing {
    /// Values of ADR 0015 § 5: 200 ms, 1 s, 300 ms.
    fn default() -> Self {
        Self {
            ping_period_ms: 200,
            link_timeout_ms: 1_000,
            drive_refresh_ms: 300,
        }
    }
}

/// Answer of the rover to an accepted [`Hello`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Welcome {
    /// Negotiated version.
    pub version: u16,
    /// Session timing.
    pub timing: Timing,
}

/// Why the adapter refused an order before it reached the rover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Refusal {
    /// The command queue is full or closed. `Stop` and `EmergencyStop` are first
    /// retried for up to the link timeout: they get this refusal only if the
    /// queue stays full that long (control loop stalled, left to the core
    /// watchdog), if the service is stopping, or if the control loop is gone.
    QueueFull,
    /// A value is not acceptable for the rover.
    InvalidValue,
    /// The rover does not support this order.
    Unsupported,
}

/// First-level acknowledgement, given by the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AckOutcome {
    /// Valid and queued for the control thread.
    Queued,
    /// Refused by the adapter.
    Refused(Refusal),
}

/// Why the state machine of the rover refused an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Rejection {
    /// Not valid in the current state.
    NotAllowedInState,
    /// The active mode owns the head.
    HeadBusy,
    /// The halt cause has not cleared.
    HaltCauseActive,
    /// A reason this version of the protocol does not know.
    Other,
}

/// Second-level acknowledgement: result of the state machine (ADR 0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Verdict {
    /// Accepted (for indicators: relayed, not necessarily applied).
    Accepted,
    /// Refused by the rover.
    Rejected(Rejection),
}

/// Why the rover is halted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HaltCause {
    /// Emergency stop requested.
    EmergencyStop,
    /// Hardware fault.
    Fault,
    /// Battery critically low.
    BatteryCritical,
    /// Control loop stalled (watchdog).
    LoopStalled,
    /// A cause this version of the protocol does not know.
    Other,
}

/// State of the rover, as on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum State {
    /// Starting.
    Booting,
    /// Stopped, ready.
    Idle,
    /// Driving in a mode.
    Active(Mode),
    /// Halted.
    Halted(HaltCause),
    /// Shutting down.
    ShuttingDown,
    /// A state this version of the protocol does not know.
    Other,
}

/// Distance reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Range {
    /// Nothing measured yet.
    Unknown,
    /// Measured, no echo (nothing in range).
    NoEcho,
    /// Distance in millimetres.
    Millimetres(u16),
}

/// Line sensors (left, center, right).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Line {
    /// Left sensor sees the line.
    pub left: bool,
    /// Center sensor sees the line.
    pub center: bool,
    /// Right sensor sees the line.
    pub right: bool,
}

/// Periodic telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Telemetry {
    /// State of the rover.
    pub state: State,
    /// Filtered battery voltage in millivolts, if known.
    pub battery_mv: Option<u16>,
    /// Last distance reading.
    pub range: Range,
    /// Last line reading, if any.
    pub line: Option<Line>,
    /// Power applied to the left side.
    pub left: Permille,
    /// Power applied to the right side.
    pub right: Permille,
}

/// Safety rule that intervened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Trip {
    /// No fresh drive order within the manual command timeout.
    CommandTimeout,
    /// Link timeout.
    LinkTimeout,
    /// Control loop stalled.
    LoopStalled,
    /// Battery critically low.
    BatteryCritical,
    /// A rule this version of the protocol does not know.
    Other,
}

/// Event relayed from the rover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Event {
    /// State transition.
    StateChanged {
        /// Previous state.
        from: State,
        /// New state.
        to: State,
    },
    /// Periodic telemetry (if subscribed).
    Telemetry(Telemetry),
    /// A safety rule intervened.
    SafetyTripped(Trip),
    /// Battery under the warning threshold (millivolts).
    BatteryLow {
        /// Filtered voltage.
        battery_mv: u16,
    },
}

/// Why a session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GoodbyeReason {
    /// No protocol version in common.
    UnsupportedVersion,
    /// A session of this channel is already open (no takeover asked).
    Busy,
    /// Replaced by a newer session that asked for a takeover.
    Replaced,
    /// No valid frame within the link timeout.
    LinkTimeout,
    /// The peer sent something invalid.
    ProtocolError,
    /// The rover is shutting down.
    Shutdown,
    /// Normal end asked by the client.
    ClientRequest,
}

/// One piece of a JPEG image (see [`crate::video`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoChunk {
    /// Image number, increasing.
    pub frame: u32,
    /// Index of this piece, from 0.
    pub index: u16,
    /// Number of pieces of the image.
    pub count: u16,
    /// Bytes of the piece.
    pub data: Vec<u8>,
}

/// Message from the rover to the browser.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServerMessage {
    /// Accepts the [`Hello`].
    Welcome(Welcome),
    /// First-level acknowledgement of the client frame `seq`.
    Ack {
        /// Frame number of the order.
        seq: u32,
        /// Adapter decision.
        outcome: AckOutcome,
    },
    /// Result of the order of client frame `seq` (ADR 0016).
    Outcome {
        /// Frame number of the order.
        seq: u32,
        /// State-machine decision.
        verdict: Verdict,
    },
    /// Answer to [`ClientMessage::Ping`].
    Pong {
        /// Echo of `client_ms`.
        client_ms: u32,
        /// Current state.
        state: State,
    },
    /// Rover event.
    Event(Event),
    /// One piece of a video image (video channel only).
    Video(VideoChunk),
    /// End of the session.
    Goodbye(GoodbyeReason),
}

/// What travels in one Noise transport message: a numbered message.
///
/// Within one direction of a session, frames are numbered 1, 2, 3… with no
/// gap (the receiver refuses anything else). The number lets the rover
/// acknowledge an order (`Ack`, `Outcome`) and the receiver detect a
/// misbehaving peer; Noise already rejects replayed or reordered messages.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Frame<M> {
    /// Frame number, from 1.
    pub seq: u32,
    /// Content.
    pub message: M,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_negotiation_picks_the_highest_common_version() {
        let a = VersionRange::new(1, 3).unwrap();
        let b = VersionRange::new(2, 5).unwrap();
        assert_eq!(a.negotiate(b), Some(3));
        assert_eq!(b.negotiate(a), Some(3));
        let c = VersionRange::new(4, 5).unwrap();
        assert_eq!(a.negotiate(c), None);
        assert_eq!(VersionRange::new(2, 1), None);
        assert_eq!(
            VersionRange::CURRENT.negotiate(VersionRange::CURRENT),
            Some(1)
        );
    }

    #[test]
    fn bounded_values_refuse_out_of_range() {
        assert_eq!(Permille::try_from(1000).unwrap().get(), 1000);
        assert_eq!(Permille::try_from(-1000).unwrap().get(), -1000);
        assert!(Permille::try_from(1001).is_err());
        assert!(Permille::try_from(i16::MIN).is_err());
        assert!(HeadDegrees::try_from(90).is_ok());
        assert!(HeadDegrees::try_from(-91).is_err());
    }

    #[test]
    fn only_discrete_orders_are_acknowledged() {
        assert!(ClientMessage::Stop.is_acknowledged());
        assert!(ClientMessage::EmergencyStop.is_acknowledged());
        assert!(
            !ClientMessage::Drive {
                throttle: Permille::ZERO,
                turn: Permille::ZERO
            }
            .is_acknowledged()
        );
        assert!(!ClientMessage::Ping { client_ms: 0 }.is_acknowledged());
    }
}
