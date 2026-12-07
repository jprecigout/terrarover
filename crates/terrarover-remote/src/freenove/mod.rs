//! Adapter for the TCP protocol of the Freenove 4WD Smart Car client (ADR 0009).
//!
//! Two independent servers, each accepting **one** client at a time like the
//! reference Python server:
//!
//! - [`FreenoveRemoteServer`] (port [`DEFAULT_COMMAND_PORT`]): `CMD_*` text
//!   lines in both directions;
//! - [`VideoServer`] (port [`DEFAULT_VIDEO_PORT`]): JPEG frames, each one
//!   prefixed with its length as a little-endian `u32`.
//!
//! Both are started with `spawn`, which returns a [`ServerHandle`]: dropping
//! the handle (or calling [`ServerHandle::join`]) stops the server thread
//! within one poll interval plus, at worst, one write timeout.
//!
//! Security limit (ADR 0009): the protocol has no authentication; anyone who
//! can reach the ports can drive the rover. Bind to a trusted interface.

pub mod command_server;
pub mod keepalive;
pub mod protocol;
pub mod video_server;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub use command_server::{CommandServerConfig, FreenoveRemoteServer};
pub use keepalive::TcpKeepalive;
pub use protocol::{ProtocolError, Session, encode_event};
pub use video_server::{VideoServer, VideoServerConfig};

/// TCP port of the Freenove command channel.
pub const DEFAULT_COMMAND_PORT: u16 = 5000;

/// TCP port of the Freenove video channel.
pub const DEFAULT_VIDEO_PORT: u16 = 8000;

/// Stack size of the server threads: they only parse short lines and copy
/// frames, so the 2 MiB default would waste address space on the Zero 2 W
/// (ADR 0003).
const SERVER_STACK_SIZE: usize = 256 * 1024;

/// Error raised while starting or stopping a server.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RemoteError {
    /// The listening socket could not be created.
    #[error("cannot listen on {address}")]
    Bind {
        /// Requested address, as given by the caller.
        address: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The listening socket could not be configured or queried.
    #[error("cannot configure the listening socket")]
    Socket(#[source] std::io::Error),
    /// The server thread could not be started.
    #[error("cannot start the {name} thread")]
    Spawn {
        /// Thread name.
        name: &'static str,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The server thread panicked.
    #[error("the {name} thread panicked")]
    Panicked {
        /// Thread name.
        name: &'static str,
    },
}

/// Running server thread; stops it when dropped (RAII pattern).
///
/// The stop request is a shared flag that the server polls at least once per
/// poll interval: no blocking call of the server waits longer than that
/// interval, except a frame or line write, bounded by the write timeout, and,
/// for the web server, one connection, bounded by its `handshake_timeout`.
#[derive(Debug)]
pub struct ServerHandle {
    name: &'static str,
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Spawns `body` on a named thread with the server stack size.
    pub(crate) fn spawn(
        name: &'static str,
        local_addr: SocketAddr,
        body: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> Result<Self, RemoteError> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .stack_size(SERVER_STACK_SIZE)
            .spawn(move || body(&thread_stop))
            .map_err(|source| RemoteError::Spawn { name, source })?;
        Ok(Self {
            name,
            local_addr,
            stop,
            thread: Some(thread),
        })
    }

    /// Address the server listens on (useful when bound to port 0).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Asks the server to stop, without waiting.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Returns `true` once the server thread has ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the server and waits for its thread.
    ///
    /// # Errors
    /// [`RemoteError::Panicked`] if the server thread panicked.
    pub fn join(mut self) -> Result<(), RemoteError> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> Result<(), RemoteError> {
        self.request_stop();
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| RemoteError::Panicked { name: self.name }),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // Never panic in `Drop`: a panic during unwinding would abort.
        if let Err(error) = self.stop_and_join() {
            tracing::error!(%error, "server thread ended abnormally");
        }
    }
}

/// Binds a listener and switches it to non-blocking mode, so that the
/// accept loop can poll the stop flag.
pub(crate) fn bind_listener(address: &str) -> Result<TcpListener, RemoteError> {
    let listener = TcpListener::bind(address).map_err(|source| RemoteError::Bind {
        address: address.to_owned(),
        source,
    })?;
    listener
        .set_nonblocking(true)
        .map_err(RemoteError::Socket)?;
    Ok(listener)
}

/// Accepts and immediately closes every pending connection: only one client
/// is served at a time, like the Freenove server (`max_clients = 1`).
fn reject_extra_clients(listener: &TcpListener, server: &'static str) {
    while let Ok((extra, peer)) = listener.accept() {
        tracing::warn!(server, %peer, "client refused: another client is connected");
        drop(extra);
    }
}

/// Puts an accepted stream back in blocking mode: whether it inherits the
/// non-blocking flag of the listener is platform-dependent.
pub(crate) fn prepare_stream(stream: &TcpStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)
}

/// Returns `true` for the error kinds a socket read with a timeout reports
/// when the timeout expires.
pub(crate) fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn handle_stops_and_joins_the_thread() {
        let handle = ServerHandle::spawn("test-server", "127.0.0.1:1".parse().unwrap(), |stop| {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .unwrap();
        assert!(!handle.is_finished());
        assert_eq!(handle.local_addr().port(), 1);
        handle.join().unwrap();
    }

    #[test]
    fn panicking_server_is_reported() {
        let handle = ServerHandle::spawn("test-panic", "127.0.0.1:1".parse().unwrap(), |_| {
            panic!("boom")
        })
        .unwrap();
        assert!(matches!(
            handle.join(),
            Err(RemoteError::Panicked { name: "test-panic" })
        ));
    }

    #[test]
    fn bind_errors_name_the_address() {
        let error = bind_listener("not an address").unwrap_err();
        assert!(error.to_string().contains("not an address"));
    }
}
