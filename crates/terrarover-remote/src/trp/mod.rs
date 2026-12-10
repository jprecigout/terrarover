//! TRP session threads (ADR 0015 § 4 to § 8, step 5 of its plan).
//!
//! `remote-web` authenticates the browser and hands each session over
//! ([`crate::web::SessionQueue`]); two threads serve them:
//!
//! | Thread | Server | Role |
//! |---|---|---|
//! | `remote-trp-ctl` | [`TrpControlServer`] | Orders, acknowledgements, heartbeat, dead-man, events; takes the [`TrpLease`](crate::arbiter::TrpLease) that suspends Freenove |
//! | `remote-trp-video` | [`TrpVideoServer`] | Latest camera image, cut into pieces, at most `max_frame_rate` per second |
//!
//! Conversions between wire and core types are in `convert`. Each thread
//! serves one session at a time; a newer session with `takeover` replaces it.

mod control;
mod convert;
mod video;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use terrarover_core::command::{Command, Request};
use terrarover_core::units::Timestamp;
use terrarover_trp::TrpError;
use terrarover_trp::session::ServerSession;
use terrarover_trp::wire::{ClientMessage, Frame, GoodbyeReason, ServerMessage, Timing};
use tungstenite::Message;

use crate::freenove::is_timeout;
use crate::web::TrpSocket;

pub use control::{TrpControlServer, TrpControlSetup};
pub use video::{TrpVideoServer, TrpVideoSetup};

/// Settings shared by the session threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrpSessionConfig {
    /// Timing announced in `Welcome` and enforced by the rover (ADR 0015
    /// § 5): ping period, link timeout, dead-man delay.
    pub timing: Timing,
    /// Read timeout of the socket: how often the thread checks its timers,
    /// the rover events and the stop flag.
    pub poll_interval: Duration,
    /// Longest wait for one message to be written; past it the link is
    /// considered lost.
    pub write_timeout: Duration,
    /// Wait between two attempts to queue a `Stop` or `LinkLost` while the
    /// command queue is full.
    pub retry: Duration,
}

impl Default for TrpSessionConfig {
    /// 200 ms / 1 s / 300 ms (ADR 0015 § 5), polled every 20 ms.
    fn default() -> Self {
        Self {
            timing: Timing::default(),
            poll_interval: Duration::from_millis(20),
            write_timeout: Duration::from_secs(1),
            retry: Duration::from_millis(5),
        }
    }
}

/// Whether the thread must stop.
fn stopping(stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst)
}

/// Time from `since` to `now` (zero if the clock went backwards).
fn elapsed(since: Timestamp, now: Timestamp) -> Duration {
    now.elapsed().saturating_sub(since.elapsed())
}

/// Where the control logic puts requests (the command queue, or a fake in
/// tests).
pub(crate) trait Submit {
    /// Queues `request`; with `must_arrive`, retries while the queue is full.
    /// Returns whether it was queued.
    fn submit(&mut self, request: Request, must_arrive: bool) -> bool;
}

/// [`Submit`] over the bounded command queue.
///
/// Retries wait with real `sleep`s, so their budget is measured with the
/// real `Instant`, not the injected `Clock` (same for [`SessionGuard`]).
pub(crate) struct QueueSink<'a> {
    commands: &'a SyncSender<Request>,
    stop: &'a AtomicBool,
    retry: Duration,
    /// Longest retry of a `must_arrive` request: the session thread must
    /// keep reading its socket (takeover, link timeout) even if the control
    /// loop is stuck.
    budget: Duration,
}

impl<'a> QueueSink<'a> {
    pub(crate) fn new(
        commands: &'a SyncSender<Request>,
        stop: &'a AtomicBool,
        retry: Duration,
        budget: Duration,
    ) -> Self {
        Self {
            commands,
            stop,
            retry,
            budget,
        }
    }
}

impl Submit for QueueSink<'_> {
    fn submit(&mut self, mut request: Request, must_arrive: bool) -> bool {
        let deadline = Instant::now() + self.budget;
        loop {
            match self.commands.try_send(request) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => {
                    tracing::warn!("control loop gone, command dropped");
                    return false;
                }
                Err(TrySendError::Full(returned)) => {
                    if !must_arrive {
                        tracing::warn!(command = ?returned.command, "command queue full, command dropped");
                        return false;
                    }
                    if stopping(self.stop) {
                        tracing::warn!(command = ?returned.command, "stopping before the command could be queued");
                        return false;
                    }
                    if Instant::now() >= deadline {
                        tracing::error!(command = ?returned.command, "command queue stuck, stop order not queued");
                        return false;
                    }
                    request = returned;
                    std::thread::sleep(self.retry);
                }
            }
        }
    }
}

/// Sends `LinkLost` when dropped (RAII pattern): any end of a control
/// session, a panic of its thread included, stops the rover (ADR 0015 § 5).
///
/// The send is retried while the queue is full, for at most `budget` (the
/// link timeout), whatever the stop flag: a `Drop` must never block forever,
/// and past that budget the control loop is stuck and the watchdog of the
/// core takes over (ADR 0011).
#[derive(Debug)]
pub(crate) struct SessionGuard {
    commands: SyncSender<Request>,
    retry: Duration,
    budget: Duration,
}

impl SessionGuard {
    pub(crate) fn new(commands: SyncSender<Request>, retry: Duration, budget: Duration) -> Self {
        Self {
            commands,
            retry,
            budget,
        }
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let deadline = Instant::now() + self.budget;
        let mut request = Request::from(Command::LinkLost);
        loop {
            match self.commands.try_send(request) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => return,
                Err(TrySendError::Full(returned)) => {
                    if Instant::now() >= deadline {
                        tracing::error!("LinkLost could not be queued: command queue stuck");
                        return;
                    }
                    request = returned;
                    std::thread::sleep(self.retry);
                }
            }
        }
    }
}

/// What one read of the link gave.
#[derive(Debug)]
pub(crate) enum Received {
    /// A valid frame.
    Frame(Frame<ClientMessage>),
    /// Nothing within the poll interval (or a control frame).
    Nothing,
    /// The client closed the connection, or it broke.
    Closed,
    /// The client sent something invalid.
    Invalid(TrpError),
}

/// An established session over its WebSocket.
pub(crate) struct Link {
    socket: TrpSocket,
    session: ServerSession,
    peer: SocketAddr,
}

impl Link {
    /// Removes the handshake deadline and sets the session timeouts; `None`
    /// (logged) if the socket refuses them.
    pub(crate) fn open(
        mut socket: TrpSocket,
        session: ServerSession,
        config: &TrpSessionConfig,
        peer: SocketAddr,
    ) -> Option<Self> {
        // The handshake deadline would cut the session ~2 s after accept.
        socket.get_mut().sock.set_deadline(None);
        let tcp = socket.get_ref().sock.get_ref();
        let timeouts = tcp
            .set_read_timeout(Some(config.poll_interval))
            .and_then(|()| tcp.set_write_timeout(Some(config.write_timeout)));
        if let Err(error) = timeouts {
            tracing::warn!(%peer, %error, "cannot set the session timeouts");
            return None;
        }
        Some(Self {
            socket,
            session,
            peer,
        })
    }

    /// Encrypts and sends a message.
    pub(crate) fn send(&mut self, message: ServerMessage) -> Result<(), ()> {
        match self.session.send(message) {
            Ok((_, bytes)) => self.send_raw(bytes),
            Err(error) => {
                tracing::warn!(peer = %self.peer, %error, "cannot encrypt a TRP message");
                Err(())
            }
        }
    }

    /// Sends already encrypted bytes; a failure (including a write timeout)
    /// means the link is lost.
    pub(crate) fn send_raw(&mut self, bytes: Vec<u8>) -> Result<(), ()> {
        self.socket.send(Message::binary(bytes)).map_err(|error| {
            tracing::info!(peer = %self.peer, %error, "TRP link lost while writing");
        })
    }

    /// Reads at most one message within the poll interval.
    pub(crate) fn receive(&mut self) -> Received {
        match self.socket.read() {
            Ok(Message::Binary(bytes)) => match self.session.receive(&bytes) {
                Ok(frame) => Received::Frame(frame),
                Err(error) => Received::Invalid(error),
            },
            Ok(Message::Ping(_) | Message::Pong(_)) => Received::Nothing,
            Ok(Message::Close(_)) => Received::Closed,
            Ok(_) => Received::Invalid(TrpError::UnexpectedMessage("non-binary message")),
            // `tungstenite` keeps a partly read message: the next call
            // resumes it.
            Err(tungstenite::Error::Io(error)) if is_timeout(&error) => Received::Nothing,
            Err(_) => Received::Closed,
        }
    }

    /// Sends `Goodbye(reason)` and closes, ignoring errors (the session
    /// ends either way).
    pub(crate) fn close(&mut self, reason: GoodbyeReason) {
        let _ = self.send(ServerMessage::Goodbye(reason));
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}
