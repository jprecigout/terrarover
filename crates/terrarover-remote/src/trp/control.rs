//! TRP control session: orders, acknowledgements, heartbeat, dead-man and
//! events (ADR 0015 § 4 to § 7).
//!
//! Split in two (functional core, imperative shell):
//! - [`ControlLogic`]: what to do with a frame, an event or the passing of
//!   time; no socket, no thread, tested with plain timestamps;
//! - [`TrpControlServer`]: the `remote-trp-ctl` thread, which takes the
//!   sessions authenticated by `remote-web`, feeds the logic and carries out
//!   what it returns.
//!
//! ```mermaid
//! sequenceDiagram
//!     participant B as Browser
//!     participant T as remote-trp-ctl
//!     participant A as RemoteArbiter
//!     participant Q as command queue
//!     T->>A: enter_trp (TrpLease)
//!     T->>Q: Stop (retried)
//!     T-->>B: Welcome
//!     loop every 100 ms while driving
//!         B->>T: Drive
//!         T->>Q: Drive (anonymous request)
//!     end
//!     B->>T: SetMode (seq 7)
//!     T->>Q: Request { id, SetMode }
//!     T-->>B: Ack { 7, Queued }
//!     Q-->>T: CommandOutcome { id } (event)
//!     T-->>B: Outcome { 7, verdict }
//! ```

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

use terrarover_core::command::{Command, ModeKind, Request, RequestId, RequestIds};
use terrarover_core::event::RoverEvent;
use terrarover_core::ports::Clock;
use terrarover_core::units::Timestamp;
use terrarover_trp::wire::{
    AckOutcome, ClientMessage, Event, Frame, GoodbyeReason, Refusal, ServerMessage, State, Verdict,
};

use super::{Link, Received, SessionGuard, Submit, TrpSessionConfig, convert, elapsed};
use crate::arbiter::RemoteArbiter;
use crate::freenove::{RemoteError, ServerHandle};
use crate::web::{NewSession, SessionInbox};

/// Thread name, also used in log records.
const NAME: &str = "remote-trp-ctl";

/// Largest number of orders waiting for their outcome; the oldest is
/// forgotten beyond (its `Outcome` is then never sent; the page shows the
/// order without a result, ADR 0016 note 5).
const MAX_PENDING: usize = 64;

/// What the session must do, returned by [`ControlLogic`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Output {
    /// Send this message.
    Send(ServerMessage),
    /// Send `Goodbye(reason)` and end the session.
    Close(GoodbyeReason),
}

/// Decisions of a control session, without I/O.
#[derive(Debug)]
pub(crate) struct ControlLogic {
    link_timeout: Duration,
    drive_refresh: Duration,
    /// Last valid frame of the client (heartbeat).
    last_frame: Timestamp,
    /// Last drive order asking for motion; `None` when the controls are
    /// released (dead-man disarmed).
    last_motion: Option<Timestamp>,
    /// Periodic telemetry wanted.
    telemetry: bool,
    /// Last known state of the rover, for `Pong`.
    state: State,
    /// Orders waiting for their outcome: request id → client frame number.
    pending: VecDeque<(RequestId, u32)>,
}

impl ControlLogic {
    /// A session opened at `now`.
    pub(crate) fn new(now: Timestamp, config: &TrpSessionConfig) -> Self {
        Self {
            link_timeout: Duration::from_millis(u64::from(config.timing.link_timeout_ms)),
            drive_refresh: Duration::from_millis(u64::from(config.timing.drive_refresh_ms)),
            last_frame: now,
            last_motion: None,
            telemetry: true,
            // Unknown until the first state change or telemetry record.
            state: State::Other,
            pending: VecDeque::new(),
        }
    }

    /// Handles a valid client frame received at `now`.
    pub(crate) fn on_frame(
        &mut self,
        now: Timestamp,
        frame: Frame<ClientMessage>,
        ids: &RequestIds,
        sink: &mut impl Submit,
        out: &mut Vec<Output>,
    ) {
        // Any valid frame proves the link (ADR 0015 § 5).
        self.last_frame = now;
        let Frame { seq, message } = frame;
        match message {
            ClientMessage::Ping { client_ms } => out.push(Output::Send(ServerMessage::Pong {
                client_ms,
                state: self.state,
            })),
            ClientMessage::Subscribe { telemetry } => self.telemetry = telemetry,
            ClientMessage::Goodbye => out.push(Output::Close(GoodbyeReason::ClientRequest)),
            // Already refused by the session; kept for exhaustiveness.
            ClientMessage::Hello(_) => out.push(Output::Close(GoodbyeReason::ProtocolError)),
            ClientMessage::Drive { .. } | ClientMessage::Wheels { .. } => {
                let Some(command) = convert::command(&message) else {
                    return;
                };
                // A stream replaced at 10 Hz: no identifier, no
                // acknowledgement; a dropped motion order is followed by the
                // next one.
                let queued = sink.submit(Request::from(command), false);
                if convert::is_motion(&message) {
                    self.last_motion = Some(now);
                } else if queued {
                    // A release is sent once: only a release that reached
                    // the rover disarms the dead-man. A dropped one leaves it
                    // armed, so the rover still stops within `drive_refresh`.
                    self.last_motion = None;
                }
            }
            _ => {
                let Some(command) = convert::command(&message) else {
                    return;
                };
                let id = ids.next();
                // Stop orders must not be lost (retried while the queue is
                // full, ADR 0015 § 6).
                let must_arrive = matches!(command, Command::Stop | Command::EmergencyStop);
                // Only an order that ends the manual drive (a stop, an
                // autonomous mode) disarms the dead-man: the rover keeps the
                // last drive order through a horn, a head move, a `Resume` or
                // `SetMode(Manual)` (core `Rover::enter` keeps a running
                // mode), so the dead-man must keep watching it.
                let replaces_drive = must_arrive
                    || matches!(command, Command::SetMode(kind) if kind != ModeKind::Manual);
                let queued = sink.submit(Request::correlated(id, command), must_arrive);
                if queued && replaces_drive {
                    // A refused order leaves the last drive order, and the
                    // dead-man, in force.
                    self.last_motion = None;
                }
                let outcome = if queued {
                    if self.pending.len() == MAX_PENDING {
                        self.pending.pop_front();
                    }
                    self.pending.push_back((id, seq));
                    AckOutcome::Queued
                } else {
                    AckOutcome::Refused(Refusal::QueueFull)
                };
                out.push(Output::Send(ServerMessage::Ack { seq, outcome }));
            }
        }
    }

    /// Relays a rover event.
    pub(crate) fn on_event(&mut self, event: &RoverEvent, out: &mut Vec<Output>) {
        let message = match event {
            RoverEvent::CommandOutcome { id, result } => {
                let Some(index) = self.pending.iter().position(|(pending, _)| pending == id) else {
                    // Another adapter's request, or a forgotten one.
                    return;
                };
                let Some((_, seq)) = self.pending.remove(index) else {
                    return;
                };
                let verdict = match result {
                    Ok(()) => Verdict::Accepted,
                    Err(reason) => Verdict::Rejected(convert::rejection(*reason)),
                };
                ServerMessage::Outcome { seq, verdict }
            }
            RoverEvent::StateChanged { from, to, .. } => {
                self.state = convert::state(*to);
                ServerMessage::Event(Event::StateChanged {
                    from: convert::state(*from),
                    to: self.state,
                })
            }
            RoverEvent::Telemetry(record) => {
                self.state = convert::state(record.state);
                if !self.telemetry {
                    return;
                }
                ServerMessage::Event(Event::Telemetry(convert::telemetry(record)))
            }
            RoverEvent::SafetyTripped(trip) => {
                ServerMessage::Event(Event::SafetyTripped(convert::trip(*trip)))
            }
            RoverEvent::BatteryLow(voltage) => ServerMessage::Event(Event::BatteryLow {
                battery_mv: convert::battery_mv(*voltage),
            }),
            _ => return,
        };
        out.push(Output::Send(message));
    }

    /// Checks the timers at `now`: link timeout, then dead-man.
    pub(crate) fn tick(&mut self, now: Timestamp, sink: &mut impl Submit, out: &mut Vec<Output>) {
        if elapsed(self.last_frame, now) > self.link_timeout {
            out.push(Output::Close(GoodbyeReason::LinkTimeout));
            return;
        }
        if let Some(since) = self.last_motion {
            if elapsed(since, now) > self.drive_refresh {
                // The client stopped repeating its drive order (frozen page,
                // hidden tab): stop the rover, keep the session (§ 5).
                tracing::info!("TRP dead-man: drive order not refreshed, stopping");
                self.last_motion = None;
                if !sink.submit(Request::from(Command::Stop), true) {
                    // Queue stuck for a whole link timeout: the watchdog of
                    // the core (ADR 0011) is the remaining safety net.
                    tracing::error!("TRP dead-man Stop could not be queued");
                }
            }
        }
    }
}

/// The `remote-trp-ctl` thread: serves one control session at a time.
///
/// Adapter pattern (entry side): turns TRP frames into [`Request`]s and
/// [`RoverEvent`]s into TRP messages.
pub struct TrpControlServer {
    /// Address of the web server the sessions come from (for the handle).
    address: SocketAddr,
    inbox: SessionInbox,
    commands: SyncSender<Request>,
    events: Receiver<RoverEvent>,
    arbiter: Arc<RemoteArbiter>,
    ids: Arc<RequestIds>,
    clock: Arc<dyn Clock>,
    config: TrpSessionConfig,
}

impl std::fmt::Debug for TrpControlServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrpControlServer")
            .field("address", &self.address)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// What the control server needs.
pub struct TrpControlSetup {
    /// Address of the web server the sessions come from. The thread has no
    /// socket of its own: this is only what its [`ServerHandle`] reports.
    pub address: SocketAddr,
    /// Control sessions authenticated by the web server.
    pub inbox: SessionInbox,
    /// Command queue of the control loop.
    pub commands: SyncSender<Request>,
    /// Events of the rover (its own `ChannelObserver`, filtered for TRP).
    pub events: Receiver<RoverEvent>,
    /// Arbiter shared with the Freenove servers.
    pub arbiter: Arc<RemoteArbiter>,
    /// Request identifier allocator shared by the adapters (ADR 0016).
    pub ids: Arc<RequestIds>,
    /// Clock of the session timers.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TrpControlSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrpControlSetup")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl TrpControlServer {
    /// Creates the server.
    #[must_use]
    pub fn new(setup: TrpControlSetup, config: TrpSessionConfig) -> Self {
        let TrpControlSetup {
            address,
            inbox,
            commands,
            events,
            arbiter,
            ids,
            clock,
        } = setup;
        Self {
            address,
            inbox,
            commands,
            events,
            arbiter,
            ids,
            clock,
            config,
        }
    }

    /// Runs the server on its own thread.
    ///
    /// # Errors
    /// [`RemoteError::Spawn`] if the thread cannot be created.
    pub fn spawn(self) -> Result<ServerHandle, RemoteError> {
        let address = self.address;
        ServerHandle::spawn(NAME, address, move |stop| self.run(stop))
    }

    /// Serves sessions on the current thread until `stop` becomes `true`.
    pub fn run(&self, stop: &AtomicBool) {
        while !super::stopping(stop) {
            let mut next = self.inbox.take_timeout(self.config.poll_interval);
            // A takeover hands the next session over without waiting.
            while let Some(new) = next.take() {
                next = self.serve(new, stop);
            }
        }
    }

    /// Serves one session; returns the session that replaced it, if any.
    fn serve(&self, new: NewSession, stop: &AtomicBool) -> Option<NewSession> {
        let NewSession {
            socket,
            peer,
            session,
            occupied: _occupied,
        } = new;
        // Order of ADR 0015 § 7: Freenove suspended, then our own Stop, so
        // that no Freenove command can come after it.
        let _lease = self.arbiter.enter_trp();
        let mut sink = super::QueueSink::new(
            &self.commands,
            stop,
            self.config.retry,
            link_budget(&self.config),
        );
        if !sink.submit(Request::from(Command::Stop), true) {
            // Without our Stop queued, the ordering guarantee of § 7 (no
            // Freenove command after it) does not hold: refuse the session.
            tracing::error!(%peer, "opening Stop not queued, TRP session refused");
            let mut socket = socket;
            // The handshake deadline may have passed while retrying: give
            // the goodbye a fresh, short one.
            socket
                .get_mut()
                .sock
                .set_deadline(Some(std::time::Instant::now() + self.config.write_timeout));
            if let Ok(goodbye) = session.refuse(GoodbyeReason::Shutdown) {
                let _ = socket.send(tungstenite::Message::binary(goodbye));
            }
            let _ = socket.close(None);
            return None;
        }
        // From here on, any end of the session, a panic included, sends
        // `LinkLost` (ADR 0015 § 5).
        let guard = SessionGuard::new(
            self.commands.clone(),
            self.config.retry,
            link_budget(&self.config),
        );
        let (session, welcome) = match session.welcome(self.config.timing) {
            Ok(opened) => opened,
            Err(error) => {
                tracing::warn!(%peer, %error, "TRP welcome failed");
                return None;
            }
        };
        let mut link = Link::open(socket, session, &self.config, peer)?;
        if link.send_raw(welcome).is_err() {
            return None;
        }
        tracing::info!(%peer, "TRP control session open");
        // Events of a previous session are stale.
        while self.events.try_recv().is_ok() {}
        let (goodbye, next) = self.session_loop(&mut link, peer, &mut sink, stop);
        // `LinkLost` first: writing the goodbye to a dead peer can take up to
        // `write_timeout` per call, the rover must not wait for it.
        drop(guard);
        if let Some(reason) = goodbye {
            link.close(reason);
        }
        next
    }

    /// Runs an open session; returns the goodbye to send (if the link still
    /// works) and the session that replaced it, if any.
    fn session_loop(
        &self,
        link: &mut Link,
        peer: SocketAddr,
        sink: &mut impl Submit,
        stop: &AtomicBool,
    ) -> (Option<GoodbyeReason>, Option<NewSession>) {
        let mut logic = ControlLogic::new(self.clock.now(), &self.config);
        let mut out = Vec::new();
        loop {
            if super::stopping(stop) {
                return (Some(GoodbyeReason::Shutdown), None);
            }
            if let Some(next) = self.inbox.try_take() {
                tracing::info!(%peer, "TRP control session replaced");
                return (Some(GoodbyeReason::Replaced), Some(next));
            }
            match link.receive() {
                Received::Frame(frame) => {
                    logic.on_frame(self.clock.now(), frame, &self.ids, sink, &mut out);
                }
                Received::Nothing => {}
                Received::Closed => {
                    tracing::info!(%peer, "TRP control session closed by the client");
                    return (None, None);
                }
                Received::Invalid(error) => {
                    tracing::warn!(%peer, %error, "invalid TRP frame");
                    return (Some(GoodbyeReason::ProtocolError), None);
                }
            }
            while let Ok(event) = self.events.try_recv() {
                logic.on_event(&event, &mut out);
            }
            logic.tick(self.clock.now(), sink, &mut out);
            for output in out.drain(..) {
                match output {
                    Output::Send(message) => {
                        if link.send(message).is_err() {
                            return (None, None);
                        }
                    }
                    Output::Close(reason) => {
                        tracing::info!(%peer, ?reason, "TRP control session ended");
                        return (Some(reason), None);
                    }
                }
            }
        }
    }
}

/// How long a `Stop` or `LinkLost` is retried while the command queue stays
/// full: the link timeout. Past it the control loop is stuck; the session is
/// not held hostage and the stop chain of the core (watchdog, ADR 0011)
/// takes over.
fn link_budget(config: &TrpSessionConfig) -> Duration {
    Duration::from_millis(u64::from(config.timing.link_timeout_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarover_core::command::{CommandRejected, ModeKind};
    use terrarover_core::state::RoverState;
    use terrarover_trp::wire::{Mode, Permille, Rejection};

    /// Records submitted requests; refuses when `full`.
    #[derive(Default)]
    struct FakeSink {
        requests: Vec<(Request, bool)>,
        full: bool,
    }

    impl Submit for FakeSink {
        fn submit(&mut self, request: Request, must_arrive: bool) -> bool {
            if self.full && !must_arrive {
                return false;
            }
            self.requests.push((request, must_arrive));
            true
        }
    }

    fn at(ms: u64) -> Timestamp {
        Timestamp::from_elapsed(Duration::from_millis(ms))
    }

    fn frame(seq: u32, message: ClientMessage) -> Frame<ClientMessage> {
        Frame { seq, message }
    }

    fn drive(throttle: i16) -> ClientMessage {
        ClientMessage::Drive {
            throttle: Permille::try_from(throttle).unwrap(),
            turn: Permille::ZERO,
        }
    }

    struct Bench {
        logic: ControlLogic,
        sink: FakeSink,
        ids: RequestIds,
        out: Vec<Output>,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                logic: ControlLogic::new(at(0), &TrpSessionConfig::default()),
                sink: FakeSink::default(),
                ids: RequestIds::new(),
                out: Vec::new(),
            }
        }

        fn frame(&mut self, ms: u64, seq: u32, message: ClientMessage) {
            self.logic.on_frame(
                at(ms),
                frame(seq, message),
                &self.ids,
                &mut self.sink,
                &mut self.out,
            );
        }

        fn tick(&mut self, ms: u64) {
            self.logic.tick(at(ms), &mut self.sink, &mut self.out);
        }

        fn commands(&self) -> Vec<Command> {
            self.sink
                .requests
                .iter()
                .map(|(r, _)| r.command.clone())
                .collect()
        }
    }

    #[test]
    fn ping_gets_a_pong_with_the_last_known_state() {
        let mut bench = Bench::new();
        bench.logic.on_event(
            &RoverEvent::StateChanged {
                from: RoverState::Idle,
                to: RoverState::Active(ModeKind::Manual),
                at: at(0),
            },
            &mut bench.out,
        );
        bench.out.clear();
        bench.frame(10, 2, ClientMessage::Ping { client_ms: 42 });
        assert_eq!(
            bench.out,
            [Output::Send(ServerMessage::Pong {
                client_ms: 42,
                state: State::Active(Mode::Manual)
            })]
        );
    }

    #[test]
    fn drive_orders_are_forwarded_without_acknowledgement() {
        let mut bench = Bench::new();
        bench.frame(0, 2, drive(500));
        assert!(bench.out.is_empty());
        let (request, must_arrive) = &bench.sink.requests[0];
        assert_eq!(request.id, None);
        assert!(!must_arrive);
    }

    #[test]
    fn dead_man_stops_a_drive_order_not_refreshed() {
        let mut bench = Bench::new();
        bench.frame(0, 2, drive(500));
        bench.frame(100, 3, drive(500));
        bench.frame(150, 4, ClientMessage::Ping { client_ms: 0 });
        bench.tick(400); // 300 ms since the last drive order: still fine
        assert_eq!(bench.commands().len(), 2);
        bench.tick(401);
        assert_eq!(bench.commands().last(), Some(&Command::Stop));
        assert!(bench.sink.requests.last().unwrap().1, "stop must arrive");
        // Disarmed: no second Stop.
        bench.tick(800);
        assert_eq!(bench.commands().len(), 3);
    }

    #[test]
    fn dropped_release_keeps_the_dead_man_armed() {
        let mut bench = Bench::new();
        bench.frame(0, 2, drive(500));
        // The release finds the queue full: it never reached the rover.
        bench.sink.full = true;
        bench.frame(50, 3, drive(0));
        bench.sink.full = false;
        bench.frame(200, 4, ClientMessage::Ping { client_ms: 0 });
        bench.tick(351);
        assert_eq!(bench.commands().last(), Some(&Command::Stop));
    }

    #[test]
    fn discrete_order_after_driving_disarms_the_dead_man() {
        let mut bench = Bench::new();
        bench.frame(0, 2, drive(500));
        bench.frame(100, 3, ClientMessage::SetMode(Mode::ObstacleAvoidance));
        bench.frame(500, 4, ClientMessage::Ping { client_ms: 0 });
        bench.tick(500);
        assert!(
            !bench.commands().contains(&Command::Stop),
            "the dead-man must not cancel the mode"
        );
    }

    #[test]
    fn orders_that_keep_the_drive_keep_the_dead_man_armed() {
        for order in [
            ClientMessage::SetBuzzer(true),
            ClientMessage::PointHead {
                pan: terrarover_trp::wire::HeadDegrees::ZERO,
                tilt: terrarover_trp::wire::HeadDegrees::ZERO,
            },
            ClientMessage::SetMode(Mode::Manual),
            ClientMessage::Resume,
        ] {
            let mut bench = Bench::new();
            bench.frame(0, 2, drive(500));
            bench.frame(100, 3, order);
            bench.frame(200, 4, ClientMessage::Ping { client_ms: 0 });
            bench.tick(301);
            assert_eq!(
                bench.commands().last(),
                Some(&Command::Stop),
                "{order:?} must not disarm the dead-man"
            );
        }
    }

    #[test]
    fn released_controls_disarm_the_dead_man() {
        let mut bench = Bench::new();
        bench.frame(0, 2, drive(500));
        bench.frame(50, 3, drive(0));
        bench.frame(900, 4, ClientMessage::Ping { client_ms: 0 });
        bench.tick(950);
        assert!(!bench.commands().contains(&Command::Stop));
    }

    #[test]
    fn silence_closes_with_link_timeout() {
        let mut bench = Bench::new();
        bench.frame(0, 2, ClientMessage::Ping { client_ms: 0 });
        bench.tick(1_000);
        assert!(bench.out.iter().all(|o| !matches!(o, Output::Close(_))));
        bench.tick(1_001);
        assert_eq!(
            bench.out.last(),
            Some(&Output::Close(GoodbyeReason::LinkTimeout))
        );
    }

    #[test]
    fn discrete_order_gets_ack_then_outcome() {
        let mut bench = Bench::new();
        bench.frame(0, 7, ClientMessage::SetMode(Mode::LineFollowing));
        assert_eq!(
            bench.out,
            [Output::Send(ServerMessage::Ack {
                seq: 7,
                outcome: AckOutcome::Queued
            })]
        );
        let id = bench.sink.requests[0].0.id.expect("correlated request");
        bench.out.clear();
        // An outcome of another adapter (same shared allocator) is ignored.
        let foreign = bench.ids.next();
        bench.logic.on_event(
            &RoverEvent::CommandOutcome {
                id: foreign,
                result: Ok(()),
            },
            &mut bench.out,
        );
        bench.logic.on_event(
            &RoverEvent::CommandOutcome {
                id,
                result: Err(CommandRejected::HeadBusy),
            },
            &mut bench.out,
        );
        assert_eq!(
            bench.out,
            [Output::Send(ServerMessage::Outcome {
                seq: 7,
                verdict: Verdict::Rejected(Rejection::HeadBusy)
            })]
        );
    }

    #[test]
    fn full_queue_refuses_ordinary_orders_but_not_stops() {
        let mut bench = Bench::new();
        bench.sink.full = true;
        bench.frame(0, 2, ClientMessage::SetBuzzer(true));
        bench.frame(0, 3, ClientMessage::EmergencyStop);
        assert_eq!(
            bench.out,
            [
                Output::Send(ServerMessage::Ack {
                    seq: 2,
                    outcome: AckOutcome::Refused(Refusal::QueueFull)
                }),
                Output::Send(ServerMessage::Ack {
                    seq: 3,
                    outcome: AckOutcome::Queued
                }),
            ]
        );
    }

    #[test]
    fn telemetry_follows_the_subscription() {
        let mut bench = Bench::new();
        let record = terrarover_core::event::Telemetry {
            at: at(0),
            state: RoverState::Idle,
            battery: None,
            distance: None,
            line: None,
            light: None,
            wheels: terrarover_core::ports::WheelSpeeds::default(),
        };
        bench
            .logic
            .on_event(&RoverEvent::Telemetry(record.clone()), &mut bench.out);
        assert_eq!(bench.out.len(), 1);
        bench.frame(0, 2, ClientMessage::Subscribe { telemetry: false });
        bench.out.clear();
        bench
            .logic
            .on_event(&RoverEvent::Telemetry(record), &mut bench.out);
        assert!(bench.out.is_empty());
        // The state is still tracked for `Pong`.
        assert_eq!(bench.logic.state, State::Idle);
    }

    #[test]
    fn goodbye_closes_the_session() {
        let mut bench = Bench::new();
        bench.frame(0, 2, ClientMessage::Goodbye);
        assert_eq!(bench.out, [Output::Close(GoodbyeReason::ClientRequest)]);
    }
}
