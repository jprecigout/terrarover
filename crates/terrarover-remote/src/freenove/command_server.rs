//! TCP command server of the Freenove protocol (port 5000).
//!
//! One thread (`remote-cmd`, ADR 0003) owns the listening socket and serves
//! one client at a time; extra connections are accepted and closed at once,
//! like the reference server (`max_clients = 1`).
//!
//! While a client is connected, the thread loops on a socket read bounded by
//! the poll interval, so that every iteration can also:
//! - forward the parsed [`Command`]s, as anonymous [`Request`]s (ADR 0016),
//!   with `try_send` (the control loop is never blocked by the network; a
//!   full queue drops an ordinary command with a warning, but a
//!   [`Command::Stop`] is retried like `LinkLost`, see below);
//! - send the telemetry received on the [`RoverEvent`] channel, encoded by the
//!   connection [`Session`];
//! - notice a stop request.
//!
//! The accepted socket gets short TCP keepalive delays
//! ([`super::keepalive`]): a connection left half-open by a Wi-Fi loss then
//! fails within a few seconds instead of waiting for the idle timeout.
//!
//! When the client disconnects, stays silent longer than the idle timeout, or
//! cannot be read from or written to, [`Command::LinkLost`] is sent (safety layer 2,
//! ADR 0007). Unlike ordinary commands it is retried until the control thread
//! takes it, because losing it could leave the rover driving. The same goes
//! for [`Command::Stop`] (key released, `CMD_MOTOR#0#0#0#0`): the Freenove
//! client sends it only once, so dropping it would keep the rover driving
//! until the command timeout. Retrying only blocks this server thread, never
//! the control loop.

use std::fmt::Display;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use terrarover_core::command::{Command, Request};
use terrarover_core::event::RoverEvent;

use super::keepalive::{self, KeepaliveSupport, TcpKeepalive};
use super::protocol::{LineBuffer, Session};
use super::{
    RemoteError, ServerHandle, bind_listener, is_timeout, prepare_stream, reject_extra_clients,
};
use crate::arbiter::RemoteArbiter;

/// Thread name, also used in log records.
const NAME: &str = "remote-cmd";

/// Settings of the command server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandServerConfig {
    /// Longest blocking wait (socket read or accept polling); bounds the
    /// reaction time to a stop request and the telemetry latency.
    pub poll_interval: Duration,
    /// A client silent for longer is considered lost (`None`: never). The
    /// Freenove client sends nothing while a key is held and polls the
    /// battery only every 60 s, so the default (75 s) only catches dead
    /// connections (Wi-Fi lost without a TCP reset).
    pub idle_timeout: Option<Duration>,
    /// Longest time a telemetry write may block before the client is dropped.
    pub write_timeout: Duration,
    /// Longest accepted line, in bytes (protection against a line without end).
    pub max_line_bytes: usize,
    /// TCP keepalive of the client socket (`None`: system defaults, i.e.
    /// no probe before two hours). Detects a dead peer in
    /// [`TcpKeepalive::detection_delay`] (5 s by default) on Linux.
    pub keepalive: Option<TcpKeepalive>,
}

impl Default for CommandServerConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(50),
            idle_timeout: Some(Duration::from_secs(75)),
            write_timeout: Duration::from_secs(1),
            max_line_bytes: 1024,
            keepalive: Some(TcpKeepalive::default()),
        }
    }
}

/// TCP server translating Freenove `CMD_*` lines into [`Command`]s and
/// [`RoverEvent`]s into telemetry lines.
///
/// Adapter pattern (driving and driven adapter of the hexagon, ADR 0009).
///
/// ```no_run
/// use std::sync::mpsc::sync_channel;
/// use terrarover_remote::freenove::{CommandServerConfig, FreenoveRemoteServer};
///
/// let (commands, _rx) = sync_channel(32);
/// let (_events, events_rx) = sync_channel(32);
/// let server = FreenoveRemoteServer::bind("0.0.0.0:5000", CommandServerConfig::default())?;
/// let handle = server.spawn(commands, events_rx)?;
/// // ... dropping `handle` stops the server.
/// # Ok::<(), terrarover_remote::RemoteError>(())
/// ```
#[derive(Debug)]
pub struct FreenoveRemoteServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: CommandServerConfig,
    /// Suspends the server while a TRP session is open (ADR 0015 § 7).
    arbiter: Arc<RemoteArbiter>,
}

impl FreenoveRemoteServer {
    /// Binds the listening socket on `address` (`host:port`, a
    /// [`SocketAddr`] or a string; use port 0 to let the system choose).
    ///
    /// # Errors
    /// [`RemoteError::Bind`] if the address is invalid or in use,
    /// [`RemoteError::Socket`] if the socket cannot be configured.
    pub fn bind(address: impl Display, config: CommandServerConfig) -> Result<Self, RemoteError> {
        let listener = bind_listener(&address.to_string())?;
        let local_addr = listener.local_addr().map_err(RemoteError::Socket)?;
        Ok(Self {
            listener,
            local_addr,
            config,
            arbiter: Arc::default(),
        })
    }

    /// Shares `arbiter` with the TRP adapter: while a TRP session is open
    /// (and during the resume delay), clients are closed or refused and no
    /// command is forwarded. Without it, the server is always open.
    #[must_use]
    pub fn with_arbiter(mut self, arbiter: Arc<RemoteArbiter>) -> Self {
        self.arbiter = arbiter;
        self
    }

    /// Address actually bound.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Runs the server on its own thread.
    ///
    /// # Errors
    /// [`RemoteError::Spawn`] if the thread cannot be created.
    pub fn spawn(
        self,
        commands: SyncSender<Request>,
        events: Receiver<RoverEvent>,
    ) -> Result<ServerHandle, RemoteError> {
        let local_addr = self.local_addr;
        ServerHandle::spawn(NAME, local_addr, move |stop| {
            self.run(&commands, &events, stop);
        })
    }

    /// Serves clients on the current thread until `stop` becomes `true`.
    pub fn run(
        &self,
        commands: &SyncSender<Request>,
        events: &Receiver<RoverEvent>,
        stop: &AtomicBool,
    ) {
        tracing::info!(address = %self.local_addr, "command server listening");
        while !stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, peer)) if !self.arbiter.freenove_allowed() => {
                    tracing::info!(%peer, "client refused: a TRP session drives the rover");
                    drop(stream);
                }
                Ok((stream, peer)) => {
                    self.serve(stream, peer, commands, events, stop);
                    // Gated: if the client was closed because a TRP session
                    // opened, the TRP adapter has queued its own `Stop` and a
                    // late `LinkLost` would brake the browser's rover.
                    send_reliably(
                        commands,
                        &self.arbiter,
                        Command::LinkLost,
                        stop,
                        self.config.poll_interval,
                    );
                }
                Err(error) if is_timeout(&error) => {
                    // No client: keep the event queue fresh so that a new
                    // client does not receive stale telemetry.
                    events.try_iter().for_each(drop);
                    std::thread::sleep(self.config.poll_interval);
                }
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    std::thread::sleep(self.config.poll_interval);
                }
            }
        }
        tracing::info!("command server stopped");
    }

    /// Serves one client until it leaves, fails, or a stop is requested.
    fn serve(
        &self,
        mut stream: TcpStream,
        peer: SocketAddr,
        commands: &SyncSender<Request>,
        events: &Receiver<RoverEvent>,
        stop: &AtomicBool,
    ) {
        let config = &self.config;
        if let Err(error) = configure_client(&stream, config, peer) {
            tracing::warn!(%peer, %error, "cannot configure client socket");
            return;
        }
        tracing::info!(%peer, "client connected");
        events.try_iter().for_each(drop);

        let mut session = Session::new();
        let mut lines = LineBuffer::new(config.max_line_bytes);
        let mut buffer = [0_u8; 1024];
        let mut last_received = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            reject_extra_clients(&self.listener, NAME);
            if !self.arbiter.freenove_allowed() {
                tracing::info!(%peer, "client closed: a TRP session drives the rover");
                return;
            }
            match stream.read(&mut buffer) {
                Ok(0) => {
                    tracing::info!(%peer, "client disconnected");
                    return;
                }
                Ok(read) => {
                    last_received = Instant::now();
                    lines.push(&buffer[..read], |line| {
                        forward_line(
                            line,
                            &mut session,
                            Gate {
                                commands,
                                arbiter: &self.arbiter,
                                stop,
                                retry: config.poll_interval,
                            },
                            peer,
                        );
                    });
                }
                Err(error) if is_timeout(&error) => {}
                Err(error) => {
                    tracing::warn!(%peer, %error, "client read failed");
                    return;
                }
            }
            if config
                .idle_timeout
                .is_some_and(|timeout| last_received.elapsed() > timeout)
            {
                tracing::warn!(%peer, "client silent for too long, closing the link");
                return;
            }
            for event in events.try_iter() {
                if let Some(text) = session.encode_event(&event) {
                    if let Err(error) = stream.write_all(text.as_bytes()) {
                        tracing::warn!(%peer, %error, "client write failed");
                        return;
                    }
                }
            }
        }
    }
}

/// Configures an accepted client socket: blocking mode with timeouts
/// (mandatory) and TCP keepalive (best effort).
///
/// A keepalive failure is only logged: it shortens the detection of a dead
/// peer but the idle timeout still bounds it, so refusing the client would
/// cost more than it protects.
///
/// # Errors
/// The socket cannot be switched to blocking mode or given its timeouts.
fn configure_client(
    stream: &TcpStream,
    config: &CommandServerConfig,
    peer: SocketAddr,
) -> std::io::Result<()> {
    prepare_stream(stream)?;
    stream.set_read_timeout(Some(config.poll_interval))?;
    stream.set_write_timeout(Some(config.write_timeout))?;
    if let Some(settings) = &config.keepalive {
        match keepalive::apply(stream, settings) {
            Ok(KeepaliveSupport::Applied) => {}
            Ok(KeepaliveSupport::Unsupported) => {
                tracing::debug!(%peer, "TCP keepalive delays not supported on this platform");
            }
            Err(error) => {
                tracing::warn!(%peer, %error, "cannot enable TCP keepalive, relying on the idle timeout");
            }
        }
    }
    Ok(())
}

/// Where a command goes: the command queue, behind the arbiter.
#[derive(Clone, Copy)]
struct Gate<'a> {
    commands: &'a SyncSender<Request>,
    arbiter: &'a RemoteArbiter,
    stop: &'a AtomicBool,
    retry: Duration,
}

/// Parses one line and forwards the resulting command, if any.
///
/// Ordinary commands are dropped when the queue is full; a
/// [`Command::Stop`] is retried every `retry` (see [`send_reliably`]).
/// Nothing is forwarded while a TRP session drives the rover.
fn forward_line(
    line: Result<&str, super::ProtocolError>,
    session: &mut Session,
    gate: Gate<'_>,
    peer: SocketAddr,
) {
    let command = match line.and_then(|text| session.handle_line(text)) {
        Ok(Some(command)) => command,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%peer, %error, "line ignored");
            return;
        }
    };
    tracing::debug!(%peer, ?command, "command received");
    if command == Command::Stop {
        send_reliably(gate.commands, gate.arbiter, command, gate.stop, gate.retry);
        return;
    }
    // Freenove never waits for an outcome: anonymous request (ADR 0016).
    // Queued under the arbiter lock (see `RemoteArbiter::with_freenove`).
    match gate
        .arbiter
        .with_freenove(|| gate.commands.try_send(command.into()))
    {
        Some(Ok(())) => {}
        Some(Err(TrySendError::Full(request))) => {
            tracing::warn!(command = ?request.command, "command queue full, command dropped");
        }
        Some(Err(TrySendError::Disconnected(_))) => {
            tracing::warn!("control loop gone, command dropped");
        }
        None => tracing::info!("command dropped: a TRP session drives the rover"),
    }
}

/// Sends a command that stops the rover ([`Command::LinkLost`],
/// [`Command::Stop`]), retrying every `retry` while the queue is full:
/// unlike an ordinary command it must not be lost. Gives up only if the
/// control loop is gone, a stop of the server is requested, or a TRP session
/// took over (it has queued its own `Stop`). Each attempt runs under the
/// arbiter lock; the lock is released while waiting.
fn send_reliably(
    commands: &SyncSender<Request>,
    arbiter: &RemoteArbiter,
    command: Command,
    stop: &AtomicBool,
    retry: Duration,
) {
    // Kept for the log: the request itself moves into each attempt.
    let wanted = command.clone();
    let mut request = Request::from(command);
    loop {
        let Some(result) = arbiter.with_freenove(|| commands.try_send(request)) else {
            tracing::info!(command = ?wanted, "not sent: a TRP session drives the rover");
            return;
        };
        match result {
            Ok(()) | Err(TrySendError::Disconnected(_)) => return,
            Err(TrySendError::Full(returned)) => {
                if stop.load(Ordering::SeqCst) {
                    tracing::warn!(command = ?returned.command, "server stopping before the command could be queued");
                    return;
                }
                request = returned;
                std::thread::sleep(retry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    /// Accepted side of a loopback connection, as the server gets it from
    /// its non-blocking listener (plus the client, kept open).
    fn accepted_pair() -> (TcpStream, TcpStream, SocketAddr) {
        let listener = super::super::bind_listener("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((accepted, peer)) => return (accepted, client, peer),
                Err(error) if is_timeout(&error) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn accepted_client_gets_the_configured_keepalive() {
        use rustix::net::sockopt;

        let (accepted, _client, peer) = accepted_pair();
        let config = CommandServerConfig::default();
        configure_client(&accepted, &config, peer).unwrap();
        assert!(sockopt::socket_keepalive(&accepted).unwrap());
        assert_eq!(
            sockopt::tcp_keepidle(&accepted).unwrap(),
            Duration::from_secs(2)
        );
        assert_eq!(
            sockopt::tcp_keepintvl(&accepted).unwrap(),
            Duration::from_secs(1)
        );
        assert_eq!(sockopt::tcp_keepcnt(&accepted).unwrap(), 3);
        // Rounded to the kernel tick, hence no exact comparison.
        assert!(accepted.read_timeout().unwrap().is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keepalive_can_be_disabled() {
        let (accepted, _client, peer) = accepted_pair();
        let config = CommandServerConfig {
            keepalive: None,
            ..CommandServerConfig::default()
        };
        configure_client(&accepted, &config, peer).unwrap();
        assert!(!rustix::net::sockopt::socket_keepalive(&accepted).unwrap());
    }

    #[test]
    fn keepalive_failure_does_not_refuse_the_client() {
        let (accepted, _client, peer) = accepted_pair();
        let config = CommandServerConfig {
            // Above the kernel limit (127 probes): `setsockopt` fails.
            keepalive: Some(TcpKeepalive {
                count: 1_000,
                ..TcpKeepalive::default()
            }),
            ..CommandServerConfig::default()
        };
        assert!(configure_client(&accepted, &config, peer).is_ok());
    }

    #[test]
    fn link_lost_is_retried_until_queued() {
        let (tx, rx) = sync_channel::<Request>(1);
        tx.try_send(Command::Stop.into()).unwrap();
        let stop = AtomicBool::new(false);
        let consumer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let first = rx.recv().unwrap().command;
            let second = rx.recv().unwrap().command;
            (first, second)
        });
        send_reliably(
            &tx,
            &RemoteArbiter::default(),
            Command::LinkLost,
            &stop,
            Duration::from_millis(1),
        );
        assert_eq!(consumer.join().unwrap(), (Command::Stop, Command::LinkLost));
    }

    #[test]
    fn link_lost_gives_up_on_stop_or_disconnection() {
        let (tx, rx) = sync_channel(1);
        tx.try_send(Command::Stop.into()).unwrap();
        send_reliably(
            &tx,
            &RemoteArbiter::default(),
            Command::LinkLost,
            &AtomicBool::new(true),
            Duration::from_millis(1),
        );
        drop(rx);
        send_reliably(
            &tx,
            &RemoteArbiter::default(),
            Command::LinkLost,
            &AtomicBool::new(false),
            Duration::from_millis(1),
        );
    }

    #[test]
    fn invalid_lines_are_not_forwarded() {
        let (tx, rx) = sync_channel(4);
        let mut session = Session::new();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let stop = AtomicBool::new(false);
        let retry = Duration::from_millis(1);
        let arbiter = RemoteArbiter::default();
        forward_line(
            Ok("CMD_NOPE"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        forward_line(
            Ok("CMD_POWER"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        forward_line(
            Ok("CMD_BUZZER#1"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        assert_eq!(
            rx.try_iter()
                .map(|request| request.command)
                .collect::<Vec<_>>(),
            [Command::SetBuzzer(true)]
        );
    }

    #[test]
    fn full_queue_drops_ordinary_commands() {
        let (tx, rx) = sync_channel(1);
        let mut session = Session::new();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let stop = AtomicBool::new(false);
        let retry = Duration::from_millis(1);
        let arbiter = RemoteArbiter::default();
        forward_line(
            Ok("CMD_BUZZER#1"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        forward_line(
            Ok("CMD_BUZZER#0"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        assert_eq!(
            rx.try_iter()
                .map(|request| request.command)
                .collect::<Vec<_>>(),
            [Command::SetBuzzer(true)]
        );
    }

    #[test]
    fn stop_is_retried_while_the_queue_is_full() {
        let (tx, rx) = sync_channel::<Request>(1);
        let mut session = Session::new();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let stop = AtomicBool::new(false);
        tx.try_send(Command::SetBuzzer(true).into()).unwrap();
        let consumer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            [rx.recv().unwrap().command, rx.recv().unwrap().command]
        });
        // `CMD_MOTOR#0#0#0#0` (key released) must reach the rover.
        forward_line(
            Ok("CMD_MOTOR#0#0#0#0"),
            &mut session,
            gate(
                &tx,
                &RemoteArbiter::default(),
                &stop,
                Duration::from_millis(1),
            ),
            peer,
        );
        assert_eq!(
            consumer.join().unwrap(),
            [Command::SetBuzzer(true), Command::Stop]
        );
    }

    fn gate<'a>(
        commands: &'a SyncSender<Request>,
        arbiter: &'a RemoteArbiter,
        stop: &'a AtomicBool,
        retry: Duration,
    ) -> Gate<'a> {
        Gate {
            commands,
            arbiter,
            stop,
            retry,
        }
    }

    /// Arbiter suspended by a TRP session, as long as the lease is held.
    fn trp_arbiter() -> (Arc<RemoteArbiter>, crate::arbiter::TrpLease) {
        let arbiter = Arc::new(RemoteArbiter::default());
        let lease = arbiter.enter_trp();
        (arbiter, lease)
    }

    #[test]
    fn nothing_is_forwarded_while_trp_drives() {
        let (tx, rx) = sync_channel(4);
        let mut session = Session::new();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let stop = AtomicBool::new(false);
        let (arbiter, _lease) = trp_arbiter();
        let retry = Duration::from_millis(1);
        forward_line(
            Ok("CMD_BUZZER#1"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        // A key release (`Stop`) and the end of the link (`LinkLost`) are
        // not sent either: the TRP adapter queued its own `Stop`, and a late
        // Freenove `Stop` or `LinkLost` would brake the browser's rover.
        forward_line(
            Ok("CMD_MOTOR#0#0#0#0"),
            &mut session,
            gate(&tx, &arbiter, &stop, retry),
            peer,
        );
        send_reliably(&tx, &arbiter, Command::LinkLost, &stop, retry);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn reliable_send_gives_up_when_trp_takes_over_while_retrying() {
        let (tx, rx) = sync_channel::<Request>(1);
        tx.try_send(Command::SetBuzzer(true).into()).unwrap();
        let arbiter = Arc::new(RemoteArbiter::default());
        let taker = Arc::clone(&arbiter);
        // The lease is returned (kept alive) until the end of the test.
        let switch = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            taker.enter_trp()
        });
        // Retries while the queue is full, then gives up once TRP drives.
        send_reliably(
            &tx,
            &arbiter,
            Command::Stop,
            &AtomicBool::new(false),
            Duration::from_millis(1),
        );
        let _lease = switch.join().unwrap();
        assert_eq!(
            rx.try_iter().map(|r| r.command).collect::<Vec<_>>(),
            [Command::SetBuzzer(true)]
        );
    }
}
