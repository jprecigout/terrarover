//! Socket with an overall deadline (ADR 0015 § 9).
//!
//! Socket timeouts (`SO_RCVTIMEO`) bound **one** system call. A TLS or
//! WebSocket read is many of them: `rustls` keeps reading until a whole TLS
//! record has arrived, so a client sending one byte just before each timeout
//! would hold the reading thread for hours (slowloris). [`DeadlineStream`]
//! re-arms the timeout with the time left **before every** read and write,
//! and fails with `TimedOut` once the deadline has passed: the whole
//! exchange, however many calls it takes, ends by the deadline.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Instant;

/// TCP stream whose reads and writes all end by an overall deadline.
///
/// Thin wrapper over `TcpStream`. Without a deadline (`None`), the socket
/// timeouts set by the owner apply unchanged.
#[derive(Debug)]
pub struct DeadlineStream {
    inner: TcpStream,
    deadline: Option<Instant>,
}

impl DeadlineStream {
    /// Wraps `inner`; every operation must end by `deadline`.
    #[must_use]
    pub fn new(inner: TcpStream, deadline: Option<Instant>) -> Self {
        Self { inner, deadline }
    }

    /// Replaces the deadline. `None` removes it: the caller then sets the
    /// socket timeouts it needs through [`DeadlineStream::get_ref`] (they
    /// still hold the last re-armed values, usually close to zero).
    pub fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    /// The TCP stream, e.g. to set its timeouts.
    #[must_use]
    pub fn get_ref(&self) -> &TcpStream {
        &self.inner
    }

    /// Sets the read or write timeout to the time left; `TimedOut` when the
    /// deadline has passed.
    fn arm(&self, write: bool) -> io::Result<()> {
        let Some(deadline) = self.deadline else {
            return Ok(());
        };
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "deadline exceeded"))?;
        if write {
            self.inner.set_write_timeout(Some(left))
        } else {
            self.inner.set_read_timeout(Some(left))
        }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.arm(false)?;
        self.inner.read(buffer)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.arm(true)?;
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Nothing to bound: a `TcpStream` keeps no buffer, its flush does
        // not block.
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Duration;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn trickling_peer_cannot_outlast_the_deadline() {
        let (mut client, server) = pair();
        let deadline = Instant::now() + Duration::from_millis(300);
        let mut stream = DeadlineStream::new(server, Some(deadline));
        // One byte every 50 ms: each read returns quickly, but reading keeps
        // going only until the deadline.
        let feeder = std::thread::spawn(move || {
            for _ in 0..40 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = Instant::now();
        let mut buffer = [0_u8; 1];
        let error = loop {
            if let Err(error) = stream.read(&mut buffer) {
                break error;
            }
        };
        assert!(matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        assert!(started.elapsed() < Duration::from_millis(600));
        drop(stream);
        feeder.join().unwrap();
    }

    #[test]
    fn without_deadline_the_socket_timeouts_apply() {
        let (_client, server) = pair();
        server
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let mut stream = DeadlineStream::new(server, None);
        let mut buffer = [0_u8; 1];
        let started = Instant::now();
        assert!(stream.read(&mut buffer).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
