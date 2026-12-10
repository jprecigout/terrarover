//! Video session of the browser (`/trp/video`, ADR 0015 § 8).
//!
//! A separate session on its own WebSocket, so that images never delay a
//! `Ping` or a `Stop` of the control session. The client must ping it too:
//! the rover closes a silent video session after the link timeout and turns
//! the camera off (ADR 0015, note 30). Images arrive in pieces and are
//! reassembled by `terrarover_trp::video::Assembler`; the page only gets
//! complete JPEG images.

use terrarover_trp::video::Assembler;
use terrarover_trp::wire::Channel;
use terrarover_trp::{ClientMessage, Psk, ServerMessage};

use crate::connection::{Connection, Received};
use crate::error::PilotError;
use crate::heartbeat::{Heartbeat, OPEN_TIMEOUT};
use crate::time::Millis;
use crate::update::{Update, goodbye_label, state_label};

/// Video session of the page.
#[derive(Debug)]
pub struct VideoPilot {
    connection: Connection,
    started: Millis,
    heartbeat: Option<Heartbeat>,
    assembler: Assembler,
    /// Last complete image not yet taken (older ones are dropped: the page
    /// only ever shows the latest).
    image: Option<Vec<u8>>,
    updates: Vec<Update>,
}

impl VideoPilot {
    /// Starts a video session at `now`; the first handshake message is
    /// queued.
    ///
    /// # Errors
    /// [`PilotError::Trp`] if the handshake cannot be built.
    pub fn new(psk: &Psk, takeover: bool, now: Millis) -> Result<Self, PilotError> {
        Ok(Self {
            connection: Connection::start(psk, Channel::Video, takeover)?,
            started: now,
            heartbeat: None,
            assembler: Assembler::new(),
            image: None,
            updates: Vec::new(),
        })
    }

    /// Whether the session is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.connection.is_open()
    }

    /// Whether the session has ended.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.connection.is_closed()
    }

    /// Reads one WebSocket binary message received at `now`.
    pub fn receive(&mut self, bytes: &[u8], now: Millis) {
        match self.connection.receive(bytes) {
            Ok(Received::HelloQueued) => {}
            Ok(Received::Opened(welcome)) => {
                self.heartbeat = Some(Heartbeat::new(&welcome.timing, now));
                self.updates
                    .push(Update::opened(welcome.version, &welcome.timing));
            }
            Ok(Received::Message(message)) => {
                if let Some(heartbeat) = &mut self.heartbeat {
                    heartbeat.heard(now);
                }
                match message {
                    ServerMessage::Video(chunk) => {
                        if let Some(image) = self.assembler.push(chunk) {
                            self.image = Some(image);
                        }
                    }
                    ServerMessage::Pong { client_ms, state } => self.updates.push(Update::Pong {
                        rtt_ms: now.wrapping_u32().wrapping_sub(client_ms),
                        state: state_label(state),
                    }),
                    // Refused by the session on the video channel.
                    _ => {}
                }
            }
            Ok(Received::Closed(reason)) => self.updates.push(Update::Closed {
                reason: goodbye_label(reason),
            }),
            Err(PilotError::NotOpen) => {}
            Err(error) => {
                self.updates.push(Update::Failed {
                    error: error.to_string(),
                });
                self.connection.abort();
            }
        }
    }

    /// Advances the timers to `now`: opening timeout, link watchdog and
    /// `Ping`.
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
        if !heartbeat.ping_due(now) {
            return;
        }
        // (No `let` chain: the workspace supports Rust 1.85.)
        let ping = ClientMessage::Ping {
            client_ms: now.wrapping_u32(),
        };
        if let Err(error @ PilotError::Trp(_)) = self.connection.send(ping) {
            // `Connection::send` has already closed the session.
            self.updates.push(Update::Failed {
                error: error.to_string(),
            });
        }
    }

    /// Ends the session in an orderly way (the rover turns the camera off).
    pub fn goodbye(&mut self) {
        self.connection.close();
    }

    /// Latest complete JPEG image, if a new one arrived.
    pub fn take_image(&mut self) -> Option<Vec<u8>> {
        self.image.take()
    }

    /// Next WebSocket binary message to send, oldest first.
    pub fn take_outgoing(&mut self) -> Option<Vec<u8>> {
        self.connection.take_outgoing()
    }

    /// Updates produced since the last call, oldest first.
    pub fn take_updates(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.updates)
    }
}

#[cfg(test)]
mod tests {
    use terrarover_trp::video::split;
    use terrarover_trp::wire::{GoodbyeReason, State, Timing};

    use super::*;
    use crate::connection::tests::{authenticate, psk};

    fn at(ms: u64) -> Millis {
        Millis::new(ms)
    }

    fn open() -> (VideoPilot, terrarover_trp::session::ServerSession) {
        let mut pilot = VideoPilot::new(&psk(), false, at(0)).unwrap();
        let auth = authenticate(&mut pilot.connection, &psk());
        let (rover, welcome) = auth.welcome(Timing::default()).unwrap();
        pilot.receive(&welcome, at(0));
        assert!(pilot.is_open());
        assert_eq!(
            pilot.take_updates(),
            vec![Update::opened(1, &Timing::default())]
        );
        (pilot, rover)
    }

    #[test]
    fn images_are_reassembled_and_only_the_latest_is_kept() {
        let (mut pilot, mut rover) = open();
        let big = vec![0xAB; 70 * 1024];
        for (frame, image) in [(1, &big[..]), (2, &b"second"[..])] {
            for chunk in split(frame, image).unwrap() {
                let (_, bytes) = rover.send(ServerMessage::Video(chunk)).unwrap();
                pilot.receive(&bytes, at(10));
            }
        }
        assert_eq!(pilot.take_image().as_deref(), Some(&b"second"[..]));
        assert_eq!(pilot.take_image(), None);
    }

    #[test]
    fn pings_and_watchdog_apply_to_video_too() {
        let (mut pilot, mut rover) = open();
        pilot.poll(at(200));
        let ping = rover.receive(&pilot.take_outgoing().unwrap()).unwrap();
        assert_eq!(ping.message, ClientMessage::Ping { client_ms: 200 });
        let (_, pong) = rover
            .send(ServerMessage::Pong {
                client_ms: 200,
                state: State::Other,
            })
            .unwrap();
        pilot.receive(&pong, at(205));
        assert!(matches!(
            pilot.take_updates().as_slice(),
            [Update::Pong { rtt_ms: 5, .. }]
        ));
        pilot.poll(at(1_206));
        assert_eq!(pilot.take_updates(), vec![Update::LinkLost]);
        assert!(pilot.is_closed());
    }

    #[test]
    fn no_camera_is_reported_as_shutdown() {
        let mut pilot = VideoPilot::new(&psk(), false, at(0)).unwrap();
        let auth = authenticate(&mut pilot.connection, &psk());
        pilot.receive(&auth.refuse(GoodbyeReason::Shutdown).unwrap(), at(0));
        assert_eq!(
            pilot.take_updates(),
            vec![Update::Closed { reason: "shutdown" }]
        );
        pilot.goodbye();
        assert!(pilot.take_outgoing().is_none());
    }
}
