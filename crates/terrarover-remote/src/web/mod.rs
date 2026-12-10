//! HTTPS server of the browser client (ADR 0015 § 1, § 2, § 9).
//!
//! One thread (`remote-web`, ADR 0003) accepts connections on one port and
//! handles them **one at a time**, each within `handshake_timeout`:
//!
//! 1. TLS (`rustls`, certificate of the rover);
//! 2. one HTTP/1.1 request (module `http`): a static file of the pilot page, or a
//!    WebSocket upgrade on `/trp/control` or `/trp/video`;
//! 3. for an upgrade: the Noise handshake and the client `Hello`
//!    ([`terrarover_trp::session`]). Only a decrypted `Hello` proves that the
//!    client holds the pre-shared key; a failure delays the next attempts of
//!    that address (module `backoff`);
//! 4. the authenticated session is handed to its session thread through a
//!    [`SessionQueue`] (one per channel), which sends the `Welcome` (step 5 of
//!    the ADR 0015 plan) — or refused with `Goodbye(Busy)` if that channel
//!    already has a session and the client did not ask for a takeover.
//!
//! ```mermaid
//! sequenceDiagram
//!     participant B as Browser
//!     participant W as remote-web
//!     participant S as session thread
//!     B->>W: TLS, GET /trp/control (Upgrade)
//!     W-->>B: 101 Switching Protocols
//!     B->>W: Noise (psk, e)
//!     W-->>B: Noise (e, ee)
//!     B->>W: Hello
//!     W->>S: NewSession (bounded queue)
//!     S-->>B: Welcome
//! ```
//!
//! Every read and write of a connection goes through a [`DeadlineStream`]:
//! a client trickling bytes cannot hold the thread past `handshake_timeout`
//! (slowloris). A slow client therefore delays the others by at most that
//! much: fine for the one or two devices of the rover (ADR 0015,
//! Conséquences); a client that fails after the WebSocket upgrade (wrong
//! key, silence, garbage) also delays its own next attempts.

mod backoff;
mod http;
mod site;

use std::fmt::Display;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use terrarover_core::ports::Clock;
use terrarover_trp::codec::MAX_NOISE_MESSAGE;
use terrarover_trp::session::{Authenticated, Negotiation, ServerHandshake};
use terrarover_trp::wire::{Channel, GoodbyeReason, VersionRange};
use terrarover_trp::{Psk, TrpError};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

use crate::freenove::{RemoteError, ServerHandle, bind_listener, is_timeout, prepare_stream};
use crate::net::DeadlineStream;
use backoff::Backoff;
pub use site::{StaticFile, StaticSite};

/// Thread name, also used in log records.
const NAME: &str = "remote-web";

/// TLS configuration of the server ([`load_tls`], [`tls_config_from_pem`]),
/// named here so that the composition root needs no `rustls` dependency.
pub type TlsServerConfig = ServerConfig;

/// TLS stream of an accepted client, over a [`DeadlineStream`].
pub type TlsStream = StreamOwned<ServerConnection, DeadlineStream>;

/// WebSocket carrying one TRP session.
pub type TrpSocket = WebSocket<TlsStream>;

/// Settings of the HTTPS server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebServerConfig {
    /// Longest time to handle one connection, from accept to the handoff of
    /// the session (TLS, request, Noise, `Hello`): bounds what a slow or
    /// hostile client can hold the thread.
    pub handshake_timeout: Duration,
    /// Longest wait between two checks of the stop flag when idle.
    pub poll_interval: Duration,
    /// Largest HTTP request head, in bytes.
    pub max_request_bytes: usize,
    /// Protocol versions accepted.
    pub versions: VersionRange,
}

impl Default for WebServerConfig {
    /// Values of ADR 0015 § 3 and § 10.
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(50),
            max_request_bytes: 8 * 1024,
            versions: VersionRange::CURRENT,
        }
    }
}

/// Why the TLS configuration cannot be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TlsSetupError {
    /// A PEM file is missing or invalid.
    #[error("cannot read {what}: {source}")]
    Pem {
        /// `certificate` or `private key`.
        what: &'static str,
        /// Underlying error.
        #[source]
        source: rustls_pki_types::pem::Error,
    },
    /// The certificate file holds no certificate.
    #[error("no certificate in the certificate file")]
    NoCertificate,
    /// `rustls` refused the certificate or the key.
    #[error("invalid TLS configuration: {0}")]
    Tls(#[from] rustls::Error),
}

/// Builds the TLS configuration from PEM files (certificate chain, then
/// private key), e.g. made with `mkcert` (ADR 0015 § 2).
///
/// # Errors
/// [`TlsSetupError`] if a file cannot be read or `rustls` refuses them.
pub fn load_tls(cert_file: &Path, key_file: &Path) -> Result<Arc<ServerConfig>, TlsSetupError> {
    let certificates = CertificateDer::pem_file_iter(cert_file)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|source| TlsSetupError::Pem {
            what: "certificate",
            source,
        })?;
    let key = PrivateKeyDer::from_pem_file(key_file).map_err(|source| TlsSetupError::Pem {
        what: "private key",
        source,
    })?;
    tls_config(certificates, key)
}

/// Builds the TLS configuration from PEM contents already read (certificate
/// chain, then private key): the caller reads each file once, from the very
/// descriptor it checked, rather than letting this function reopen a path.
///
/// # Errors
/// [`TlsSetupError`] if the PEM is invalid or `rustls` refuses it.
pub fn tls_config_from_pem(
    certificate_pem: &[u8],
    key_pem: &[u8],
) -> Result<Arc<ServerConfig>, TlsSetupError> {
    let certificates = CertificateDer::pem_slice_iter(certificate_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TlsSetupError::Pem {
            what: "certificate",
            source,
        })?;
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|source| TlsSetupError::Pem {
        what: "private key",
        source,
    })?;
    tls_config(certificates, key)
}

/// Builds the TLS configuration from DER values.
///
/// # Errors
/// [`TlsSetupError::NoCertificate`] for an empty chain, [`TlsSetupError::Tls`]
/// if `rustls` refuses the certificate or the key.
pub fn tls_config(
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<ServerConfig>, TlsSetupError> {
    if certificates.is_empty() {
        return Err(TlsSetupError::NoCertificate);
    }
    // `ring` provider, chosen at build time (no process-wide default).
    // rustls deprecates it because `ring` has no post-quantum key exchange;
    // `aws-lc-rs` has one but needs CMake to cross-compile (ADR 0006). The
    // Noise layer inside has none either: accepted, ADR 0015 note 17.
    #[expect(
        deprecated,
        reason = "ring kept for cross-compilation, ADR 0015 note 17"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certificates, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// An authenticated session waiting for its thread, which must send the
/// `Welcome` ([`Authenticated::welcome`]) or refuse it.
///
/// The socket still carries the handshake deadline: the session thread
/// removes it (`socket.get_mut().sock.set_deadline(None)`) and sets its own
/// socket timeouts before serving the session.
#[derive(Debug)]
pub struct NewSession {
    /// The WebSocket (deadline of the handshake still set, see above).
    pub socket: TrpSocket,
    /// Address of the client.
    pub peer: SocketAddr,
    /// Session state: key proven, version agreed.
    pub session: Authenticated,
    /// Keeps the channel busy while the session lives (RAII): the session
    /// thread holds it as long as it serves the session.
    pub occupied: Occupied,
}

/// Web side of the handoff of one channel (control or video).
#[derive(Debug, Clone)]
pub struct SessionQueue {
    sender: SyncSender<NewSession>,
    /// Number of live sessions of the channel (waiting or served).
    sessions: Arc<AtomicUsize>,
}

/// Session-thread side of the handoff.
#[derive(Debug)]
pub struct SessionInbox {
    receiver: Receiver<NewSession>,
}

/// Creates the handoff of one channel. Capacity 1: a session arriving while
/// another one waits to be taken is refused (`Busy`).
#[must_use]
pub fn session_queue() -> (SessionQueue, SessionInbox) {
    let (sender, receiver) = sync_channel(1);
    (
        SessionQueue {
            sender,
            sessions: Arc::default(),
        },
        SessionInbox { receiver },
    )
}

/// Why a session was not handed over.
enum Refusal {
    /// A session of the channel lives and no takeover was asked, or one is
    /// already waiting.
    Busy,
    /// Nobody takes sessions any more (session thread gone).
    NoSessionThread,
}

impl SessionQueue {
    /// Hands the session over. The channel counts as busy from this moment
    /// until the [`Occupied`] guard of the session is dropped, so neither the
    /// time spent waiting in the queue nor a takeover (old and new sessions
    /// alive together) lets a session without takeover in.
    fn offer(
        &self,
        socket: TrpSocket,
        peer: SocketAddr,
        session: Authenticated,
    ) -> Result<(), Box<(Refusal, TrpSocket, Authenticated)>> {
        if self.sessions.load(Ordering::SeqCst) > 0 && !session.hello().takeover {
            return Err(Box::new((Refusal::Busy, socket, session)));
        }
        let new = NewSession {
            socket,
            peer,
            session,
            occupied: Occupied::new(&self.sessions),
        };
        self.sender.try_send(new).map_err(|error| {
            let (refusal, new) = match error {
                TrySendError::Full(new) => (Refusal::Busy, new),
                TrySendError::Disconnected(new) => (Refusal::NoSessionThread, new),
            };
            // `new.occupied` is dropped here: the count is back.
            Box::new((refusal, new.socket, new.session))
        })
    }
}

impl SessionInbox {
    /// Takes the waiting session, if any (never blocks).
    #[must_use]
    pub fn try_take(&self) -> Option<NewSession> {
        self.receiver.try_recv().ok()
    }

    /// Waits up to `timeout` for a session.
    #[must_use]
    pub fn take_timeout(&self, timeout: Duration) -> Option<NewSession> {
        self.receiver.recv_timeout(timeout).ok()
    }
}

/// One live session of a channel; the channel is busy while at least one
/// exists (RAII pattern, a counter rather than a flag so that a takeover
/// keeps it busy).
#[derive(Debug)]
pub struct Occupied {
    sessions: Arc<AtomicUsize>,
}

impl Occupied {
    fn new(sessions: &Arc<AtomicUsize>) -> Self {
        sessions.fetch_add(1, Ordering::SeqCst);
        Self {
            sessions: Arc::clone(sessions),
        }
    }
}

impl Drop for Occupied {
    fn drop(&mut self) {
        self.sessions.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What the server needs besides its address and settings.
pub struct WebSetup {
    /// TLS configuration ([`load_tls`]).
    pub tls: Arc<ServerConfig>,
    /// Pre-shared key.
    pub psk: Psk,
    /// Pilot page.
    pub site: StaticSite,
    /// Handoff of control sessions.
    pub control: SessionQueue,
    /// Handoff of video sessions.
    pub video: SessionQueue,
    /// Clock of the per-address backoff.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for WebSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSetup")
            .field("psk", &self.psk)
            .field("site", &self.site)
            .finish_non_exhaustive()
    }
}

/// HTTPS and WebSocket server of the browser client.
///
/// Adapter pattern (entry side of the hexagon): turns TLS connections into
/// authenticated TRP sessions; it never touches the rover itself.
pub struct WebServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    setup: WebSetup,
    config: WebServerConfig,
    backoff: Backoff,
}

impl std::fmt::Debug for WebServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebServer")
            .field("local_addr", &self.local_addr)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Why one connection ended without a session (logged, never fatal).
#[derive(Debug, thiserror::Error)]
enum ConnectionError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("websocket: {0}")]
    WebSocket(#[from] tungstenite::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("protocol: {0}")]
    Trp(#[from] TrpError),
    #[error("request head too large or malformed")]
    BadRequest,
    #[error("unexpected websocket message")]
    UnexpectedMessage,
}

impl WebServer {
    /// Binds the listening socket on `address` (port 0: chosen by the
    /// system).
    ///
    /// # Errors
    /// [`RemoteError::Bind`] or [`RemoteError::Socket`].
    pub fn bind(
        address: impl Display,
        setup: WebSetup,
        config: WebServerConfig,
    ) -> Result<Self, RemoteError> {
        let listener = bind_listener(&address.to_string())?;
        let local_addr = listener.local_addr().map_err(RemoteError::Socket)?;
        Ok(Self {
            listener,
            local_addr,
            setup,
            config,
            backoff: Backoff::default(),
        })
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
    pub fn spawn(mut self) -> Result<ServerHandle, RemoteError> {
        let local_addr = self.local_addr;
        ServerHandle::spawn(NAME, local_addr, move |stop| self.run(stop))
    }

    /// Serves connections on the current thread until `stop` becomes `true`.
    pub fn run(&mut self, stop: &AtomicBool) {
        tracing::info!(address = %self.local_addr, "web server listening");
        while !stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, peer)) => self.handle(stream, peer),
                Err(error) if is_timeout(&error) => std::thread::sleep(self.config.poll_interval),
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    std::thread::sleep(self.config.poll_interval);
                }
            }
        }
        tracing::info!("web server stopped");
    }

    /// Handles one connection; never fails the thread.
    fn handle(&mut self, stream: TcpStream, peer: SocketAddr) {
        if self.backoff.is_blocked(peer.ip(), self.setup.clock.now()) {
            tracing::debug!(%peer, "connection refused: authentication backoff");
            return;
        }
        let deadline = Instant::now() + self.config.handshake_timeout;
        if let Err(error) = self.serve(stream, peer, Some(deadline)) {
            tracing::debug!(%peer, %error, "connection ended");
        }
    }

    fn serve(
        &mut self,
        stream: TcpStream,
        peer: SocketAddr,
        deadline: Option<Instant>,
    ) -> Result<(), ConnectionError> {
        prepare_stream(&stream)?;
        let connection = ServerConnection::new(Arc::clone(&self.setup.tls))?;
        // Every read and write below ends by the deadline (slowloris).
        let mut tls = StreamOwned::new(connection, DeadlineStream::new(stream, deadline));
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        let head = read_head(&mut tls, self.config.max_request_bytes)?;
        match http::route(&head, &self.setup.site) {
            http::Route::File(file) => {
                let response = http::file_response(file.content_type, &file.body);
                write_and_close(&mut tls, &response)
            }
            http::Route::Reject(response) => write_and_close(&mut tls, &response),
            http::Route::Upgrade { channel, response } => {
                tls.write_all(&response)?;
                tls.flush()?;
                let config = WebSocketConfig::default()
                    .max_message_size(Some(MAX_NOISE_MESSAGE))
                    .max_frame_size(Some(MAX_NOISE_MESSAGE));
                let socket = WebSocket::from_raw_socket(tls, Role::Server, Some(config));
                self.authenticate(socket, peer, channel);
                Ok(())
            }
        }
    }

    /// Noise handshake and `Hello`, then handoff or refusal.
    fn authenticate(&mut self, mut socket: TrpSocket, peer: SocketAddr, channel: Channel) {
        let negotiation = match self.handshake(&mut socket) {
            Ok(negotiation) => negotiation,
            Err(error) => {
                // Wrong key, altered message, silence or garbage after the
                // upgrade: a real browser never fails here, so every failure
                // delays the next attempts of this address.
                let wait = self
                    .backoff
                    .record_failure(peer.ip(), self.setup.clock.now());
                tracing::warn!(%peer, %error, ?wait, "TRP authentication failed");
                close(&mut socket);
                return;
            }
        };
        // The client decrypted and sent a valid Hello: it holds the key.
        self.backoff.record_success(peer.ip());
        let authenticated = match negotiation {
            Negotiation::Agreed(authenticated) => authenticated,
            Negotiation::Refused { goodbye } => {
                tracing::info!(%peer, "TRP session refused: no common version");
                send_and_close(&mut socket, goodbye);
                return;
            }
        };
        let hello = authenticated.hello();
        if hello.channel != channel {
            tracing::warn!(%peer, ?channel, "TRP Hello does not match the path");
            refuse(socket, authenticated, GoodbyeReason::ProtocolError);
            return;
        }
        let queue = match channel {
            Channel::Control => &self.setup.control,
            Channel::Video => &self.setup.video,
        };
        // Boxed: a refused session is large (TLS and WebSocket buffers).
        match queue
            .offer(socket, peer, authenticated)
            .map_err(|refused| *refused)
        {
            Ok(()) => {
                tracing::info!(%peer, ?channel, takeover = hello.takeover, "TRP session authenticated");
            }
            Err((Refusal::Busy, socket, authenticated)) => {
                tracing::info!(%peer, ?channel, "TRP session refused: channel busy");
                refuse(socket, authenticated, GoodbyeReason::Busy);
            }
            Err((Refusal::NoSessionThread, socket, authenticated)) => {
                tracing::warn!(%peer, ?channel, "TRP session refused: no session thread");
                refuse(socket, authenticated, GoodbyeReason::Shutdown);
            }
        }
    }

    /// Runs the two handshake messages and reads the `Hello`.
    fn handshake(&self, socket: &mut TrpSocket) -> Result<Negotiation, ConnectionError> {
        let first = read_binary(socket)?;
        let (awaiting, answer) = ServerHandshake::new(&self.setup.psk)?.respond(&first)?;
        socket.send(Message::binary(answer))?;
        let hello = read_binary(socket)?;
        Ok(awaiting.receive_hello(&hello, self.config.versions)?)
    }
}

/// Reads the HTTP request head, bounded in size (and in time by the
/// [`DeadlineStream`]).
fn read_head(tls: &mut TlsStream, max_bytes: usize) -> Result<http::RequestHead, ConnectionError> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    loop {
        let read = tls.read(&mut chunk)?;
        if read == 0 {
            return Err(ConnectionError::BadRequest);
        }
        buffer.extend_from_slice(&chunk[..read]);
        let parsed = if buffer.len() > max_bytes {
            Err(http::HeadError::Malformed)
        } else {
            http::parse_head(&buffer)
        };
        match parsed {
            Ok(Some(head)) => return Ok(head),
            Ok(None) => {}
            Err(_) => {
                // Best effort: tell the client why before closing.
                let _ = write_and_close(tls, &http::error_response(400, "Bad Request"));
                return Err(ConnectionError::BadRequest);
            }
        }
    }
}

/// Writes a complete response and closes TLS.
fn write_and_close(tls: &mut TlsStream, response: &[u8]) -> Result<(), ConnectionError> {
    tls.write_all(response)?;
    tls.conn.send_close_notify();
    tls.flush()?;
    Ok(())
}

/// Reads the next binary WebSocket message.
fn read_binary(socket: &mut TrpSocket) -> Result<Vec<u8>, ConnectionError> {
    loop {
        match socket.read()? {
            Message::Binary(bytes) => return Ok(bytes.to_vec()),
            // Control frames are answered by tungstenite itself.
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Err(ConnectionError::UnexpectedMessage),
        }
    }
}

/// Refuses an authenticated session with `reason`.
fn refuse(mut socket: TrpSocket, session: Authenticated, reason: GoodbyeReason) {
    match session.refuse(reason) {
        Ok(goodbye) => send_and_close(&mut socket, goodbye),
        Err(_) => close(&mut socket),
    }
}

/// Sends a last message (a `Goodbye`) and closes, ignoring errors: the
/// connection ends either way.
fn send_and_close(socket: &mut TrpSocket, message: Vec<u8>) {
    let _ = socket.send(Message::binary(message));
    close(socket);
}

/// Starts a WebSocket close and flushes it, ignoring errors.
fn close(socket: &mut TrpSocket) {
    let _ = socket.close(None);
    let _ = socket.flush();
}
