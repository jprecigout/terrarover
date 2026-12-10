//! Control session of the browser (`/trp/control`, ADR 0015 § 4 to § 6).
//!
//! [`ControlPilot`] adds the client rules of the ADR to a [`Connection`]:
//!
//! - **heartbeat**: `Ping` every `ping_period`, link declared lost after
//!   `link_timeout` of silence from the rover ([`Heartbeat`]);
//! - **drive stream**: while the operator holds a non-zero drive order, it is
//!   repeated every 100 ms (well under the 300 ms dead-man delay of the
//!   rover); releasing sends one zero order at once. A page that freezes
//!   stops repeating, and the rover stops by itself. A stick or a finger in
//!   continuous motion changes the order on every poll: changes are sent at
//!   most every 50 ms (half the repetition period), the latest one winning,
//!   so that the rover's command queue is not flooded;
//! - **neutral first**: after the session opens, after any order that ends
//!   manual driving (`Stop`, emergency stop, autonomous mode), and whenever
//!   the rover leaves manual driving by itself (safety trip, halt, timeout:
//!   any state change to another state than manual, or telemetry showing a
//!   halt), drive orders are ignored until the controls are back at rest. A key still held
//!   during a reconnection, or a gamepad stick left pushed, cannot restart the
//!   rover by surprise;
//! - **stale drive**: a held order last sent longer ago than the rover's
//!   dead-man delay (the page froze) is not repeated: the rover has stopped
//!   or is about to, and its state change may still be on its way. The
//!   stream is disarmed as above, so that waking up never restarts the rover
//!   before the controls are released, whichever of the timer and the state
//!   change comes first (ADR 0015, note 50);
//! - **acknowledgements**: discrete orders are remembered by frame number, so
//!   that `Ack` and `Outcome` are labelled for the page (ADR 0016).
//!
//! ```mermaid
//! stateDiagram-v2
//!     [*] --> Disarmed : session open
//!     Disarmed --> Armed : drive (0, 0)
//!     Armed --> Driving : drive ≠ 0 (sent now)
//!     Driving --> Driving : same order, repeated every 100 ms
//!     Driving --> Armed : drive (0, 0) (sent once)
//!     Driving --> Disarmed : Stop, emergency stop, autonomous mode, rover stopped, stale
//!     Armed --> Disarmed : Stop, emergency stop, autonomous mode, rover stopped
//! ```

use std::collections::VecDeque;
use std::time::Duration;

use terrarover_trp::wire::{
    AckOutcome, Event, HeadDegrees, Mode, Permille, Rgb, State, Timing, Verdict,
};
use terrarover_trp::{ClientMessage, Psk, ServerMessage};

use crate::connection::{Connection, Received};
use crate::error::PilotError;
use crate::heartbeat::{Heartbeat, OPEN_TIMEOUT};
use crate::time::Millis;
use crate::update::{
    OrderKind, Update, goodbye_label, refusal_label, rejection_label, state_label, trip_label,
};

/// Most orders remembered while waiting for their `Outcome`; beyond, the
/// oldest is forgotten (its acknowledgement is then shown unlabelled). Same
/// bound as the rover side (ADR 0015, note 26).
pub const MAX_PENDING: usize = 64;

/// Repetition period of a held drive order: 10 Hz (ADR 0015 § 5).
pub const DRIVE_REPEAT: Duration = Duration::from_millis(100);

/// Shortest repetition period, whatever the rover announces.
const MIN_DRIVE_REPEAT: Duration = Duration::from_millis(20);

/// Drive orders sent to the rover (State pattern: `armed` and `current`
/// encode the states of the module diagram).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DriveStream {
    /// Controls seen at rest since the last disarm.
    armed: bool,
    /// Last order sent (throttle, turn).
    current: (Permille, Permille),
    /// When it was last sent.
    last_sent: Millis,
    /// `current` changed but is not sent yet (too soon after the last one).
    pending: bool,
    /// Repetition period while non-zero.
    repeat: Duration,
    /// Dead-man delay of the rover: a held order not sent for longer is
    /// stale.
    stale_after: Duration,
}

impl DriveStream {
    const fn disarmed(repeat: Duration, stale_after: Duration) -> Self {
        Self {
            armed: false,
            current: (Permille::ZERO, Permille::ZERO),
            last_sent: Millis::ZERO,
            pending: false,
            repeat,
            stale_after,
        }
    }

    /// Disarms a held order that the page could not repeat in time: the
    /// rover's dead-man has stopped it (or will before the next frame
    /// arrives), so sending it again would restart the rover by surprise.
    fn expire(&mut self, now: Millis) {
        if self.is_moving() && now.since(self.last_sent) > self.stale_after {
            self.disarm();
        }
    }

    /// Back to rest: the rover was told to stop, the next drive needs a
    /// release first.
    const fn disarm(&mut self) {
        self.armed = false;
        self.current = (Permille::ZERO, Permille::ZERO);
        self.pending = false;
    }

    /// Shortest gap between two changed orders.
    fn min_gap(&self) -> Duration {
        self.repeat / 2
    }

    /// Whether the order must be sent at `now`: a held order whose
    /// repetition is due, or a deferred change whose gap has passed.
    fn due(&self, now: Millis) -> bool {
        let since = now.since(self.last_sent);
        (self.pending && since >= self.min_gap()) || (self.is_moving() && since >= self.repeat)
    }

    fn is_moving(&self) -> bool {
        self.current != (Permille::ZERO, Permille::ZERO)
    }
}

/// Control session of the page.
#[derive(Debug)]
pub struct ControlPilot {
    connection: Connection,
    /// When the opening started (opening timeout).
    started: Millis,
    /// Present once the session is open.
    heartbeat: Option<Heartbeat>,
    drive: DriveStream,
    /// Orders awaiting their `Outcome`, oldest first.
    pending: VecDeque<(u32, OrderKind)>,
    updates: Vec<Update>,
}

impl ControlPilot {
    /// Starts a control session at `now`; the first handshake message is
    /// queued.
    ///
    /// `takeover`: replace the control session already open on the rover
    /// (another tab, or this page before a reconnection) instead of being
    /// refused as busy.
    ///
    /// # Errors
    /// [`PilotError::Trp`] if the handshake cannot be built.
    pub fn new(psk: &Psk, takeover: bool, now: Millis) -> Result<Self, PilotError> {
        Ok(Self {
            connection: Connection::start(psk, terrarover_trp::wire::Channel::Control, takeover)?,
            started: now,
            heartbeat: None,
            // Dead-man delay of the default timing until the `Welcome`
            // announces the rover's own; no drive order is sent before then.
            drive: DriveStream::disarmed(
                DRIVE_REPEAT,
                Duration::from_millis(Timing::default().drive_refresh_ms.into()),
            ),
            pending: VecDeque::new(),
            updates: Vec::new(),
        })
    }

    /// Whether the session is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.connection.is_open()
    }

    /// Whether the session has ended (the page then closes the WebSocket).
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.connection.is_closed()
    }

    /// Reads one WebSocket binary message received at `now`. Protocol errors
    /// are reported as [`Update::Failed`] and close the session.
    pub fn receive(&mut self, bytes: &[u8], now: Millis) {
        match self.connection.receive(bytes) {
            Ok(Received::HelloQueued) => {}
            Ok(Received::Opened(welcome)) => {
                self.heartbeat = Some(Heartbeat::new(&welcome.timing, now));
                // A third of the dead-man delay leaves two repetitions of
                // margin before the rover stops; 10 Hz at most.
                let refresh = Duration::from_millis(welcome.timing.drive_refresh_ms.into());
                self.drive = DriveStream::disarmed(
                    (refresh / 3).clamp(MIN_DRIVE_REPEAT, DRIVE_REPEAT),
                    refresh,
                );
                self.updates
                    .push(Update::opened(welcome.version, &welcome.timing));
                // The page shows the telemetry: ask for it once.
                let _ = self.send(ClientMessage::Subscribe { telemetry: true });
            }
            Ok(Received::Message(message)) => {
                if let Some(heartbeat) = &mut self.heartbeat {
                    heartbeat.heard(now);
                }
                self.handle(message, now);
            }
            Ok(Received::Closed(reason)) => {
                self.updates.push(Update::Closed {
                    reason: goodbye_label(reason),
                });
            }
            // Once closed, late messages are ignored without a new update.
            Err(PilotError::NotOpen) => {}
            Err(error) => self.fail(&error),
        }
    }

    /// Advances the timers to `now`: opening timeout, link watchdog, `Ping`
    /// and repetition of a held drive order. Call it often (every 20 ms).
    pub fn poll(&mut self, now: Millis) {
        if self.is_closed() {
            return;
        }
        let Some(heartbeat) = &mut self.heartbeat else {
            if now.since(self.started) > OPEN_TIMEOUT {
                self.updates.push(Update::Failed {
                    error: "opening timed out".to_owned(),
                });
                self.connection.abort();
            }
            return;
        };
        if heartbeat.expired(now) {
            self.updates.push(Update::LinkLost);
            self.connection.abort();
            return;
        }
        if heartbeat.ping_due(now) {
            let _ = self.send(ClientMessage::Ping {
                client_ms: now.wrapping_u32(),
            });
        }
        self.drive.expire(now);
        if self.drive.due(now) {
            self.send_drive(now);
        }
    }

    /// Sets the drive order (thousandths of full power, `-1000..=1000`;
    /// positive turn = counter-clockwise). Call it with the current state of
    /// the controls, as often as wanted: an unchanged order is only repeated
    /// by [`ControlPilot::poll`].
    ///
    /// Ignored before the session opens, and while the controls have not
    /// been at rest since the last disarm (see the module documentation).
    ///
    /// # Errors
    /// [`PilotError::InvalidValue`] if a value is out of range (nothing
    /// sent).
    pub fn drive(&mut self, throttle: i16, turn: i16, now: Millis) -> Result<(), PilotError> {
        let order = (
            Permille::try_from(throttle).map_err(PilotError::InvalidValue)?,
            Permille::try_from(turn).map_err(PilotError::InvalidValue)?,
        );
        let at_rest = order == (Permille::ZERO, Permille::ZERO);
        if !self.is_open() {
            return Ok(());
        }
        // Before anything else: a changed order after a freeze must not slip
        // through as a regular change.
        self.drive.expire(now);
        if !self.drive.armed {
            // The rover is already at rest (stop on opening or on the disarming
            // order): nothing to send, only the release to notice.
            self.drive.armed = at_rest;
            return Ok(());
        }
        if order != self.drive.current {
            // A start from rest and a release are never delayed: the first
            // moves the rover when asked, the second stops it.
            let immediate = at_rest || !self.drive.is_moving();
            self.drive.current = order;
            if immediate || now.since(self.drive.last_sent) >= self.drive.min_gap() {
                self.send_drive(now);
            } else {
                self.drive.pending = true;
            }
        }
        Ok(())
    }

    /// Stops driving and returns to idle.
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn stop(&mut self) -> Result<u32, PilotError> {
        self.order(OrderKind::Stop, ClientMessage::Stop)
    }

    /// Halts everything until [`ControlPilot::resume`].
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn emergency_stop(&mut self) -> Result<u32, PilotError> {
        self.order(OrderKind::EmergencyStop, ClientMessage::EmergencyStop)
    }

    /// Leaves the halted state if its cause has cleared.
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn resume(&mut self) -> Result<u32, PilotError> {
        self.order(OrderKind::Resume, ClientMessage::Resume)
    }

    /// Switches mode.
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn set_mode(&mut self, mode: Mode) -> Result<u32, PilotError> {
        self.order(OrderKind::SetMode, ClientMessage::SetMode(mode))
    }

    /// Orients the head (degrees, `-90..=90`; positive = left, up).
    ///
    /// # Errors
    /// [`PilotError::InvalidValue`] if an angle is out of range,
    /// [`PilotError::NotOpen`] if the session is not open.
    pub fn point_head(&mut self, pan: i16, tilt: i16) -> Result<u32, PilotError> {
        let message = ClientMessage::PointHead {
            pan: HeadDegrees::try_from(pan).map_err(PilotError::InvalidValue)?,
            tilt: HeadDegrees::try_from(tilt).map_err(PilotError::InvalidValue)?,
        };
        self.order(OrderKind::PointHead, message)
    }

    /// Buzzer on or off.
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn set_buzzer(&mut self, on: bool) -> Result<u32, PilotError> {
        self.order(OrderKind::SetBuzzer, ClientMessage::SetBuzzer(on))
    }

    /// Every LED to one color.
    ///
    /// # Errors
    /// [`PilotError::NotOpen`] before the session opens or after it closed.
    pub fn set_leds(&mut self, color: Rgb) -> Result<u32, PilotError> {
        self.order(OrderKind::SetLeds, ClientMessage::SetLeds(color))
    }

    /// Ends the session in an orderly way (`Goodbye`); the rover stops the
    /// rover and reopens Freenove after its resume delay.
    pub fn goodbye(&mut self) {
        self.connection.close();
    }

    /// Next WebSocket binary message to send, oldest first.
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        self.connection.take_outgoing()
    }

    /// Updates produced since the last call, oldest first.
    pub fn take_updates(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.updates)
    }

    /// Sends a discrete order and remembers it until its `Outcome`.
    fn order(&mut self, kind: OrderKind, message: ClientMessage) -> Result<u32, PilotError> {
        let seq = self.send(message)?;
        // These orders end manual driving on the rover: the dead-man is
        // disarmed there, so the stream restarts from rest here.
        let ends_driving = match message {
            ClientMessage::Stop | ClientMessage::EmergencyStop => true,
            ClientMessage::SetMode(mode) => mode != Mode::Manual,
            _ => false,
        };
        if ends_driving {
            self.drive.disarm();
        }
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, kind));
        Ok(seq)
    }

    /// Sends the current drive order.
    fn send_drive(&mut self, now: Millis) {
        let (throttle, turn) = self.drive.current;
        if self.send(ClientMessage::Drive { throttle, turn }).is_ok() {
            self.drive.last_sent = now;
            self.drive.pending = false;
        }
    }

    /// Sends a message; an encryption failure closes the session and is
    /// reported.
    fn send(&mut self, message: ClientMessage) -> Result<u32, PilotError> {
        let result = self.connection.send(message);
        if let Err(error @ PilotError::Trp(_)) = &result {
            self.fail(error);
        }
        result
    }

    /// Reports a fatal error and closes the session.
    fn fail(&mut self, error: &PilotError) {
        self.updates.push(Update::Failed {
            error: error.to_string(),
        });
        self.connection.abort();
    }

    /// Label of a pending order; `forget` removes it (final answer).
    fn lookup(&mut self, seq: u32, forget: bool) -> Option<OrderKind> {
        let index = self
            .pending
            .iter()
            .position(|(pending, _)| *pending == seq)?;
        if forget {
            self.pending.remove(index).map(|(_, kind)| kind)
        } else {
            Some(self.pending[index].1)
        }
    }

    /// Turns a message of the open session into updates.
    fn handle(&mut self, message: ServerMessage, now: Millis) {
        let update = match message {
            ServerMessage::Ack { seq, outcome } => {
                let refusal = match outcome {
                    AckOutcome::Queued => None,
                    AckOutcome::Refused(refusal) => Some(refusal_label(refusal)),
                };
                // A refused order never gets an `Outcome`.
                let order = self.lookup(seq, refusal.is_some());
                Update::Ack {
                    seq,
                    order,
                    refusal,
                }
            }
            ServerMessage::Outcome { seq, verdict } => Update::Outcome {
                seq,
                order: self.lookup(seq, true),
                rejection: match verdict {
                    Verdict::Accepted => None,
                    Verdict::Rejected(rejection) => Some(rejection_label(rejection)),
                },
            },
            ServerMessage::Pong { client_ms, state } => Update::Pong {
                rtt_ms: now.wrapping_u32().wrapping_sub(client_ms),
                state: state_label(state),
            },
            ServerMessage::Event(Event::StateChanged { from, to }) => {
                // The rover left manual driving on its own (trip, halt,
                // timeout) or on another order: a key still held must not
                // drive it again after a `Resume` without being released.
                if to != State::Active(Mode::Manual) {
                    self.drive.disarm();
                }
                Update::StateChanged {
                    from: state_label(from),
                    to: state_label(to),
                }
            }
            ServerMessage::Event(Event::Telemetry(telemetry)) => {
                // Same rule if the state change itself was lost (events are
                // dropped when the rover's queue is full). Only a halt: an
                // `Idle` telemetry can race the start of driving.
                if matches!(telemetry.state, State::Halted(_) | State::ShuttingDown) {
                    self.drive.disarm();
                }
                Update::telemetry(&telemetry)
            }
            ServerMessage::Event(Event::SafetyTripped(trip)) => Update::SafetyTripped {
                trip: trip_label(trip),
            },
            ServerMessage::Event(Event::BatteryLow { battery_mv }) => {
                Update::BatteryLow { battery_mv }
            }
            // Refused by the session (`Welcome` twice, video on the control
            // channel) or turned into `Received::Closed` (`Goodbye`): cannot
            // reach this point.
            ServerMessage::Welcome(_) | ServerMessage::Video(_) | ServerMessage::Goodbye(_) => {
                return;
            }
        };
        self.updates.push(update);
    }
}

#[cfg(test)]
mod tests {
    use terrarover_trp::VersionRange;
    use terrarover_trp::session::{Negotiation, ServerHandshake, ServerSession};
    use terrarover_trp::wire::{GoodbyeReason, Refusal, Rejection, State, Timing};

    use super::*;
    use crate::connection::tests::psk;

    fn at(ms: u64) -> Millis {
        Millis::new(ms)
    }

    /// Opens a control session at `now`; returns the pilot (updates and
    /// messages of the opening drained) and the rover end.
    fn open(now: Millis) -> (ControlPilot, ServerSession) {
        let mut pilot = ControlPilot::new(&psk(), false, now).unwrap();
        let first = pilot.take_outgoing().unwrap();
        let (server, answer) = ServerHandshake::new(&psk())
            .unwrap()
            .respond(&first)
            .unwrap();
        pilot.receive(&answer, now);
        let hello = pilot.take_outgoing().unwrap();
        let Negotiation::Agreed(auth) =
            server.receive_hello(&hello, VersionRange::CURRENT).unwrap()
        else {
            panic!("refused");
        };
        let (mut rover, welcome) = auth.welcome(Timing::default()).unwrap();
        pilot.receive(&welcome, now);
        assert!(pilot.is_open());
        assert_eq!(
            pilot.take_updates(),
            vec![Update::opened(1, &Timing::default())]
        );
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Subscribe { telemetry: true }]
        );
        (pilot, rover)
    }

    /// Messages the pilot queued, as read by the rover.
    fn sent(pilot: &mut ControlPilot, rover: &mut ServerSession) -> Vec<ClientMessage> {
        std::iter::from_fn(|| pilot.take_outgoing())
            .map(|bytes| rover.receive(&bytes).unwrap().message)
            .collect()
    }

    fn reply(
        pilot: &mut ControlPilot,
        rover: &mut ServerSession,
        message: ServerMessage,
        now: Millis,
    ) {
        let (_, bytes) = rover.send(message).unwrap();
        pilot.receive(&bytes, now);
    }

    fn drive(throttle: i16, turn: i16) -> ClientMessage {
        ClientMessage::Drive {
            throttle: Permille::try_from(throttle).unwrap(),
            turn: Permille::try_from(turn).unwrap(),
        }
    }

    #[test]
    fn pings_on_schedule_and_loses_a_silent_link() {
        let (mut pilot, mut rover) = open(at(0));
        pilot.poll(at(199));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.poll(at(200));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 200 }]
        );
        reply(
            &mut pilot,
            &mut rover,
            ServerMessage::Pong {
                client_ms: 200,
                state: State::Idle,
            },
            at(230),
        );
        assert_eq!(
            pilot.take_updates(),
            vec![Update::Pong {
                rtt_ms: 30,
                state: "idle".to_owned()
            }]
        );
        // Silence from 230 ms: still alive at 1230, lost after.
        pilot.poll(at(1_230));
        assert!(pilot.is_open());
        pilot.poll(at(1_231));
        assert_eq!(pilot.take_updates(), vec![Update::LinkLost]);
        assert!(pilot.is_closed());
        // Nothing more once closed.
        pilot.poll(at(5_000));
        assert!(pilot.take_outgoing().is_none());
        assert!(pilot.take_updates().is_empty());
    }

    #[test]
    fn drive_needs_neutral_first_then_repeats_while_held() {
        let (mut pilot, mut rover) = open(at(0));
        // Held through the opening: ignored until released.
        pilot.drive(500, 0, at(10)).unwrap();
        pilot.poll(at(150));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.drive(0, 0, at(160)).unwrap();
        assert!(sent(&mut pilot, &mut rover).is_empty());

        pilot.drive(500, -200, at(170)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, -200)]);
        // Same order: no new frame until the repetition period.
        pilot.drive(500, -200, at(180)).unwrap();
        pilot.poll(at(190)); // Ping due at 200, nothing yet.
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.poll(at(270));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 270 }, drive(500, -200)]
        );
        // Release: one zero order, then silence.
        pilot.drive(0, 0, at(300)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(0, 0)]);
        reply(
            &mut pilot,
            &mut rover,
            ServerMessage::Pong {
                client_ms: 270,
                state: State::Idle,
            },
            at(320),
        );
        pilot.poll(at(469));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.poll(at(470));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 470 }]
        );
    }

    #[test]
    fn a_frozen_page_needs_a_release_after_waking_up() {
        // Dead-man delay of the default timing: 300 ms.
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(10)).unwrap();
        pilot.drive(500, 0, at(20)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
        reply(
            &mut pilot,
            &mut rover,
            ServerMessage::Pong {
                client_ms: 0,
                state: State::Active(Mode::Manual),
            },
            at(30),
        );
        pilot.take_updates();
        // A late repetition within the dead-man delay is still sent.
        pilot.poll(at(320));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 320 }, drive(500, 0)]
        );
        // Frozen for longer than the dead-man delay, before the rover's
        // state change arrives: the held order is not repeated…
        pilot.poll(at(621));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 621 }]
        );
        // …nor a changed one, until the controls are released.
        pilot.drive(700, 0, at(630)).unwrap();
        pilot.poll(at(700));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.drive(0, 0, at(710)).unwrap();
        pilot.drive(500, 0, at(720)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
    }

    #[test]
    fn a_changed_order_after_a_freeze_is_not_sent() {
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(10)).unwrap();
        pilot.drive(500, 0, at(20)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
        // The page wakes up and reads the controls before its timer fires.
        pilot.drive(600, 0, at(400)).unwrap();
        assert!(sent(&mut pilot, &mut rover).is_empty());
    }

    #[test]
    fn changes_are_limited_but_release_is_immediate() {
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(100)).unwrap();
        pilot.drive(300, 0, at(110)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(300, 0)]);
        // A stick in motion: changes at 20 ms intervals, latest wins.
        pilot.drive(400, 0, at(130)).unwrap();
        pilot.drive(500, 0, at(150)).unwrap();
        pilot.poll(at(159));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.poll(at(160));
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
        // Unchanged since: repeated 100 ms after the last send.
        pilot.poll(at(259));
        let _ = sent(&mut pilot, &mut rover); // Ping due at 200.
        pilot.drive(600, 0, at(170)).unwrap(); // stale time: deferred
        pilot.drive(0, 0, at(262)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(0, 0)]);
        // Nothing left to send once released.
        pilot.poll(at(399));
        assert!(sent(&mut pilot, &mut rover).is_empty());
    }

    #[test]
    fn a_halt_decided_by_the_rover_requires_a_release() {
        use terrarover_trp::wire::{HaltCause, Range, Telemetry, Trip};
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(0)).unwrap();
        pilot.drive(700, 0, at(10)).unwrap();
        let _ = sent(&mut pilot, &mut rover);
        for message in [
            ServerMessage::Event(Event::SafetyTripped(Trip::BatteryCritical)),
            ServerMessage::Event(Event::StateChanged {
                from: State::Active(Mode::Manual),
                to: State::Halted(HaltCause::BatteryCritical),
            }),
        ] {
            reply(&mut pilot, &mut rover, message, at(50));
        }
        // Key still held: no repetition, and nothing after `Resume`.
        pilot.drive(700, 0, at(60)).unwrap();
        pilot.poll(at(150));
        pilot.resume().unwrap();
        pilot.drive(700, 0, at(160)).unwrap();
        pilot.poll(at(190));
        assert_eq!(sent(&mut pilot, &mut rover), vec![ClientMessage::Resume]);
        // Released then pushed again: driving resumes.
        pilot.drive(0, 0, at(195)).unwrap();
        pilot.drive(700, 0, at(196)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(700, 0)]);
        // A halt seen only in the telemetry disarms too.
        let telemetry = Telemetry {
            state: State::Halted(HaltCause::LoopStalled),
            battery_mv: None,
            range: Range::Unknown,
            line: None,
            left: Permille::ZERO,
            right: Permille::ZERO,
        };
        reply(
            &mut pilot,
            &mut rover,
            ServerMessage::Event(Event::Telemetry(telemetry)),
            at(197),
        );
        pilot.drive(800, 0, at(198)).unwrap();
        pilot.poll(at(199));
        assert!(sent(&mut pilot, &mut rover).is_empty());
    }

    #[test]
    fn staleness_follows_the_announced_dead_man_delay() {
        // A rover announcing 150 ms: a held order unsent for 151 ms is stale,
        // where the default timing (300 ms) would still repeat it.
        let mut pilot = ControlPilot::new(&psk(), false, at(0)).unwrap();
        let first = pilot.take_outgoing().unwrap();
        let (server, answer) = ServerHandshake::new(&psk())
            .unwrap()
            .respond(&first)
            .unwrap();
        pilot.receive(&answer, at(0));
        let Negotiation::Agreed(auth) = server
            .receive_hello(&pilot.take_outgoing().unwrap(), VersionRange::CURRENT)
            .unwrap()
        else {
            panic!("refused");
        };
        let timing = Timing {
            drive_refresh_ms: 150,
            ..Timing::default()
        };
        let (mut rover, welcome) = auth.welcome(timing).unwrap();
        pilot.receive(&welcome, at(0));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Subscribe { telemetry: true }]
        );
        pilot.drive(0, 0, at(10)).unwrap();
        pilot.drive(500, 0, at(20)).unwrap();
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
        // Repeated every 50 ms (a third of 150 ms) while the page keeps up…
        pilot.poll(at(70));
        assert_eq!(sent(&mut pilot, &mut rover), vec![drive(500, 0)]);
        // …stale 151 ms after the last frame: only the ping goes out.
        pilot.poll(at(221));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::Ping { client_ms: 221 }]
        );
    }

    #[test]
    fn repetition_period_follows_the_dead_man_delay() {
        for (refresh_ms, repeat) in [(300, 100), (120, 40), (0, 20), (3_000, 100)] {
            let mut pilot = ControlPilot::new(&psk(), false, at(0)).unwrap();
            let first = pilot.take_outgoing().unwrap();
            let (server, answer) = ServerHandshake::new(&psk())
                .unwrap()
                .respond(&first)
                .unwrap();
            pilot.receive(&answer, at(0));
            let Negotiation::Agreed(auth) = server
                .receive_hello(&pilot.take_outgoing().unwrap(), VersionRange::CURRENT)
                .unwrap()
            else {
                panic!("refused");
            };
            let timing = Timing {
                drive_refresh_ms: refresh_ms,
                ..Timing::default()
            };
            let (_, welcome) = auth.welcome(timing).unwrap();
            pilot.receive(&welcome, at(0));
            assert_eq!(
                pilot.drive.repeat,
                Duration::from_millis(repeat),
                "{refresh_ms}"
            );
        }
    }

    #[test]
    fn a_deferred_change_is_dropped_by_a_disarm() {
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(100)).unwrap();
        pilot.drive(300, 0, at(110)).unwrap();
        pilot.drive(600, 0, at(120)).unwrap(); // deferred (10 ms after)
        pilot.stop().unwrap();
        pilot.poll(at(190));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![drive(300, 0), ClientMessage::Stop]
        );
    }

    #[test]
    fn disarming_orders_require_a_release() {
        let (mut pilot, mut rover) = open(at(0));
        pilot.drive(0, 0, at(0)).unwrap();
        pilot.drive(800, 0, at(10)).unwrap();
        let _ = sent(&mut pilot, &mut rover);
        pilot.emergency_stop().unwrap();
        // The key is still held: no drive order, no repetition.
        pilot.drive(800, 0, at(20)).unwrap();
        pilot.poll(at(150));
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::EmergencyStop]
        );
        // Manual mode and indicators do not disarm.
        pilot.drive(0, 0, at(160)).unwrap();
        pilot.drive(300, 0, at(170)).unwrap();
        pilot.set_mode(Mode::Manual).unwrap();
        pilot.set_buzzer(true).unwrap();
        // 50 ms after the previous drive order: sent at once.
        pilot.drive(400, 0, at(220)).unwrap();
        let messages = sent(&mut pilot, &mut rover);
        assert_eq!(messages.last(), Some(&drive(400, 0)));
        // An autonomous mode does.
        pilot.set_mode(Mode::LineFollowing).unwrap();
        pilot.drive(400, 0, at(230)).unwrap();
        assert_eq!(
            sent(&mut pilot, &mut rover),
            vec![ClientMessage::SetMode(Mode::LineFollowing)]
        );
    }

    #[test]
    fn acknowledgements_are_labelled() {
        let (mut pilot, mut rover) = open(at(0));
        let mode = pilot.set_mode(Mode::LineFollowing).unwrap();
        let leds = pilot.set_leds(Rgb::default()).unwrap();
        let _ = sent(&mut pilot, &mut rover);
        for message in [
            ServerMessage::Ack {
                seq: mode,
                outcome: AckOutcome::Queued,
            },
            ServerMessage::Ack {
                seq: leds,
                outcome: AckOutcome::Refused(Refusal::QueueFull),
            },
            ServerMessage::Outcome {
                seq: mode,
                verdict: Verdict::Rejected(Rejection::HeadBusy),
            },
            // Already answered: unlabelled.
            ServerMessage::Outcome {
                seq: leds,
                verdict: Verdict::Accepted,
            },
        ] {
            reply(&mut pilot, &mut rover, message, at(10));
        }
        assert_eq!(
            pilot.take_updates(),
            vec![
                Update::Ack {
                    seq: mode,
                    order: Some(OrderKind::SetMode),
                    refusal: None
                },
                Update::Ack {
                    seq: leds,
                    order: Some(OrderKind::SetLeds),
                    refusal: Some("queue-full")
                },
                Update::Outcome {
                    seq: mode,
                    order: Some(OrderKind::SetMode),
                    rejection: Some("head-busy")
                },
                Update::Outcome {
                    seq: leds,
                    order: None,
                    rejection: None
                },
            ]
        );
    }

    #[test]
    fn pending_orders_are_bounded() {
        let (mut pilot, _rover) = open(at(0));
        let first = pilot.set_buzzer(true).unwrap();
        for _ in 0..MAX_PENDING {
            pilot.set_buzzer(false).unwrap();
        }
        assert_eq!(pilot.pending.len(), MAX_PENDING);
        assert_eq!(pilot.lookup(first, false), None);
    }

    #[test]
    fn invalid_values_and_closed_sessions_send_nothing() {
        let (mut pilot, mut rover) = open(at(0));
        assert!(matches!(
            pilot.drive(1_001, 0, at(0)),
            Err(PilotError::InvalidValue(_))
        ));
        assert!(matches!(
            pilot.point_head(0, 91),
            Err(PilotError::InvalidValue(_))
        ));
        assert!(sent(&mut pilot, &mut rover).is_empty());
        pilot.goodbye();
        assert_eq!(sent(&mut pilot, &mut rover), vec![ClientMessage::Goodbye]);
        assert!(matches!(pilot.stop(), Err(PilotError::NotOpen)));
    }

    #[test]
    fn opening_times_out_and_rover_goodbye_is_reported() {
        let mut pilot = ControlPilot::new(&psk(), false, at(1_000)).unwrap();
        pilot.poll(at(6_000));
        assert!(pilot.take_updates().is_empty());
        pilot.poll(at(6_001));
        assert!(matches!(
            pilot.take_updates().as_slice(),
            [Update::Failed { .. }]
        ));
        assert!(pilot.is_closed());

        let (mut pilot, mut rover) = open(at(0));
        reply(
            &mut pilot,
            &mut rover,
            ServerMessage::Goodbye(GoodbyeReason::Replaced),
            at(10),
        );
        assert_eq!(
            pilot.take_updates(),
            vec![Update::Closed { reason: "replaced" }]
        );
        assert!(pilot.is_closed());
    }

    #[test]
    fn garbage_fails_the_session() {
        let (mut pilot, _rover) = open(at(0));
        pilot.receive(b"not a noise message", at(10));
        assert!(matches!(
            pilot.take_updates().as_slice(),
            [Update::Failed { .. }]
        ));
        assert!(pilot.is_closed());
    }
}
