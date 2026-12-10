//! Native pilot client: the session logic of the browser page
//! (`terrarover-pilot-web`, the very code compiled to WebAssembly), driven
//! over a real TLS + WebSocket connection by a loop that plays the part of
//! `www/app.js` (ADR 0015, step 8 of its plan).
//!
//! The page calls a method of its link, then sends what the link queued,
//! displays its updates and closes the socket once the link is closed
//! (`Session` class of `app.js`); a timer advances the link every 20 ms. A
//! [`Session`] does the same, with a socket read slice in place of the
//! browser event loop. A test that stops calling [`Session::tick`] plays a
//! frozen page: nothing is sent, nothing is read, the socket stays open.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rustls_pki_types::CertificateDer;
use terrarover_pilot_web::reconnect::Ending;
use terrarover_pilot_web::{ControlPilot, Millis, Update, VideoPilot};
use tungstenite::{Message, WebSocket};

use super::{ClientTls, TIMEOUT, connect_wss};

/// Timer period of the page (`POLL_MS` of `app.js`).
pub const POLL: Duration = Duration::from_millis(20);

/// Longest wait for incoming data in one [`Session::tick`]: short, so that a
/// tick stays close to the page timer.
const READ_SLICE: Duration = Duration::from_millis(2);

/// Page clock (`performance.now()`): milliseconds since the test started.
#[derive(Debug, Clone, Copy)]
pub struct PageClock {
    origin: Instant,
}

impl PageClock {
    /// Clock starting now.
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }

    /// Current page time.
    pub fn now(self) -> Millis {
        Millis::new(u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX))
    }
}

/// What the page loop needs from a link (`ControlLink` or `VideoLink` of the
/// `wasm-bindgen` facade, here their plain Rust types).
pub trait Link {
    /// Reads one WebSocket binary message.
    fn receive(&mut self, bytes: &[u8], now: Millis);
    /// Advances the timers.
    fn poll(&mut self, now: Millis);
    /// Next message to send.
    fn take_outgoing(&mut self) -> Option<Vec<u8>>;
    /// Updates since the last call.
    fn take_updates(&mut self) -> Vec<Update>;
    /// Whether the session is open.
    fn is_open(&self) -> bool;
    /// Whether the session has ended.
    fn is_closed(&self) -> bool;
    /// Orderly end (`Goodbye`).
    fn goodbye(&mut self);
    /// Latest complete image (video only).
    fn take_image(&mut self) -> Option<Vec<u8>> {
        None
    }
}

impl Link for ControlPilot {
    fn receive(&mut self, bytes: &[u8], now: Millis) {
        Self::receive(self, bytes, now);
    }
    fn poll(&mut self, now: Millis) {
        Self::poll(self, now);
    }
    fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        Self::take_outgoing(self)
    }
    fn take_updates(&mut self) -> Vec<Update> {
        Self::take_updates(self)
    }
    fn is_open(&self) -> bool {
        Self::is_open(self)
    }
    fn is_closed(&self) -> bool {
        Self::is_closed(self)
    }
    fn goodbye(&mut self) {
        Self::goodbye(self);
    }
}

impl Link for VideoPilot {
    fn receive(&mut self, bytes: &[u8], now: Millis) {
        Self::receive(self, bytes, now);
    }
    fn poll(&mut self, now: Millis) {
        Self::poll(self, now);
    }
    fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        Self::take_outgoing(self)
    }
    fn take_updates(&mut self) -> Vec<Update> {
        Self::take_updates(self)
    }
    fn is_open(&self) -> bool {
        Self::is_open(self)
    }
    fn is_closed(&self) -> bool {
        Self::is_closed(self)
    }
    fn goodbye(&mut self) {
        Self::goodbye(self);
    }
    fn take_image(&mut self) -> Option<Vec<u8>> {
        Self::take_image(self)
    }
}

/// Who ended a session (`origin` of `Session.end` in `app.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// The page closed it ([`Session::close`]).
    Local,
    /// The link reported its end (closed, link lost, failed).
    Link,
    /// The socket closed under the link.
    Socket,
}

/// One TRP session of the page: a WebSocket and its link.
pub struct Session<L: Link> {
    link: L,
    /// `None` once the session has ended (socket closed).
    socket: Option<WebSocket<ClientTls>>,
    clock: PageClock,
    ever_open: bool,
    /// Last update explaining an end (closed, link lost, failed).
    end_reason: Option<Update>,
    ended: Option<Origin>,
    /// Every update shown so far, oldest first.
    updates: Vec<Update>,
    /// Every complete image received, oldest first.
    images: Vec<Vec<u8>>,
}

impl<L: Link> Session<L> {
    /// Opens the WebSocket of `path` on the rover at `address` and sends the
    /// first handshake message that `link` queued.
    ///
    /// # Panics
    /// If the TLS or WebSocket opening fails.
    pub fn open(
        address: SocketAddr,
        path: &str,
        certificate: &CertificateDer<'static>,
        link: L,
        clock: PageClock,
    ) -> Self {
        let socket = connect_wss(address, path, certificate);
        // Short reads: a tick must not wait for the rover (the browser
        // delivers messages as events instead).
        socket
            .get_ref()
            .get_ref()
            .set_read_timeout(Some(READ_SLICE))
            .unwrap();
        let mut session = Self {
            link,
            socket: Some(socket),
            clock,
            ever_open: false,
            end_reason: None,
            ended: None,
            updates: Vec::new(),
            images: Vec::new(),
        };
        session.after_call();
        session
    }

    /// One timer tick of the page: deliver what arrived, advance the timers,
    /// send what the link queued.
    pub fn tick(&mut self) {
        if self.ended.is_some() {
            return;
        }
        let mut socket_closed = false;
        while let Some(socket) = &mut self.socket {
            match socket.read() {
                Ok(Message::Binary(bytes)) => {
                    self.link.receive(&bytes, self.clock.now());
                    self.after_call();
                }
                // Text is ignored by the page; pings are answered by
                // tungstenite.
                Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
                Ok(Message::Close(_)) => {
                    socket_closed = true;
                    break;
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    break;
                }
                // End of stream, reset, protocol error: the socket is gone.
                Err(_) => {
                    socket_closed = true;
                    break;
                }
            }
            if self.ended.is_some() {
                return;
            }
        }
        if socket_closed {
            self.end(Origin::Socket);
            return;
        }
        self.link.poll(self.clock.now());
        self.after_call();
    }

    /// Calls a method of the link at the current page time, then sends and
    /// displays as the page does after any call.
    pub fn call<R>(&mut self, method: impl FnOnce(&mut L, Millis) -> R) -> R {
        let result = method(&mut self.link, self.clock.now());
        self.after_call();
        result
    }

    /// Orderly close by the page (`Goodbye`, then socket close).
    pub fn close(&mut self) {
        if self.ended.is_some() {
            return;
        }
        self.link.goodbye();
        self.end(Origin::Local);
    }

    /// Ticks at the page pace for `duration`.
    pub fn run_for(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            self.tick();
            std::thread::sleep(POLL);
        }
    }

    /// Ticks at the page pace until `condition` holds.
    ///
    /// # Panics
    /// After [`TIMEOUT`], naming `what`.
    pub fn run_until(&mut self, what: &str, mut condition: impl FnMut(&Self) -> bool) {
        pace(what, || {
            self.tick();
            condition(self)
        });
    }

    /// Whether the session is open (and not ended by the page).
    pub fn is_open(&self) -> bool {
        self.ended.is_none() && self.link.is_open()
    }

    /// Whether the session has ended.
    pub fn has_ended(&self) -> bool {
        self.ended.is_some()
    }

    /// Whether the session opened at some point.
    pub fn ever_open(&self) -> bool {
        self.ever_open
    }

    /// Why the session ended, as the page tells the reconnection policy
    /// (`endName` of `app.js`); `None` while it lives.
    pub fn ending(&self) -> Option<Ending> {
        let origin = self.ended?;
        let name = match (origin, &self.end_reason) {
            (Origin::Local, _) => "local",
            (_, None) => "socket",
            (_, Some(Update::Closed { reason })) => reason,
            (_, Some(Update::LinkLost)) => "link-lost",
            (_, Some(_)) => "failed",
        };
        Some(Ending::from_label(name))
    }

    /// Every update shown so far, oldest first.
    pub fn updates(&self) -> &[Update] {
        &self.updates
    }

    /// Whether an update satisfies `predicate`.
    pub fn saw(&self, predicate: impl Fn(&Update) -> bool) -> bool {
        self.updates.iter().any(predicate)
    }

    /// Whether the rover announced a transition to `state` (label of
    /// `update::state_label`).
    pub fn saw_state(&self, state: &str) -> bool {
        self.saw(|update| matches!(update, Update::StateChanged { to, .. } if to == state))
    }

    /// Second-level acknowledgement of the order `seq`: `Some(None)` if
    /// accepted, `Some(Some(reason))` if rejected, `None` if not yet known.
    pub fn outcome(&self, seq: u32) -> Option<Option<&'static str>> {
        self.updates.iter().find_map(|update| match update {
            Update::Outcome {
                seq: s, rejection, ..
            } if *s == seq => Some(*rejection),
            _ => None,
        })
    }

    /// First-level acknowledgement of the order `seq`: `Some(None)` if
    /// queued, `Some(Some(reason))` if refused, `None` if not yet known.
    pub fn ack(&self, seq: u32) -> Option<Option<&'static str>> {
        self.updates.iter().find_map(|update| match update {
            Update::Ack {
                seq: s, refusal, ..
            } if *s == seq => Some(*refusal),
            _ => None,
        })
    }

    /// Every complete image received so far.
    pub fn images(&self) -> &[Vec<u8>] {
        &self.images
    }

    /// Sends what the link queued, records its updates and images, and
    /// closes the socket once the link is closed (`afterCall` of `app.js`).
    fn after_call(&mut self) {
        if self.ended.is_some() {
            return;
        }
        self.flush();
        for update in self.link.take_updates() {
            if matches!(update, Update::Opened { .. }) {
                self.ever_open = true;
            }
            if matches!(
                update,
                Update::Closed { .. } | Update::LinkLost | Update::Failed { .. }
            ) {
                self.end_reason = Some(update.clone());
            }
            self.updates.push(update);
        }
        if let Some(image) = self.link.take_image() {
            self.images.push(image);
        }
        if self.link.is_closed() {
            self.end(Origin::Link);
        }
    }

    fn flush(&mut self) {
        let Some(socket) = &mut self.socket else {
            return;
        };
        while let Some(message) = self.link.take_outgoing() {
            if socket.send(Message::binary(message)).is_err() {
                // The socket is gone: the next tick notices it.
                return;
            }
        }
    }

    fn end(&mut self, origin: Origin) {
        if self.ended.is_some() {
            return;
        }
        self.ended = Some(origin);
        self.flush();
        if let Some(mut socket) = self.socket.take() {
            // Closing after send, as the browser does; errors mean the
            // socket was already closed.
            let _ = socket.close(None);
            let _ = socket.flush();
        }
    }
}

/// Repeats `step` at the page pace until it returns `true`.
///
/// # Panics
/// After [`TIMEOUT`], naming `what`.
pub fn pace(what: &str, mut step: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !step() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(POLL);
    }
}
