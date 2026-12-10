//! TRP video session: the latest camera image, cut into pieces (ADR 0015
//! § 8).
//!
//! A separate connection from the control session, so that images never
//! delay a `Ping` or a `Stop` (head-of-line blocking on one TCP connection).
//! No queue: when an image is ready, the latest one is sent; images produced
//! in between are skipped. The session also answers `Ping` and closes after
//! the link timeout, like the control session, but it never drives the rover:
//! it takes no lease and sends no `LinkLost`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use terrarover_core::ports::{CameraSettings, Clock};
use terrarover_core::units::Timestamp;
use terrarover_trp::video;
use terrarover_trp::wire::{ClientMessage, GoodbyeReason, ServerMessage, State};

use super::{Link, Received, TrpSessionConfig, elapsed};
use crate::camera::SharedCamera;
use crate::freenove::{RemoteError, ServerHandle};
use crate::web::{NewSession, SessionInbox};

/// Thread name, also used in log records.
const NAME: &str = "remote-trp-video";

/// What the video server needs.
pub struct TrpVideoSetup {
    /// Address of the web server the sessions come from. The thread has no
    /// socket of its own: this is only what its [`ServerHandle`] reports.
    pub address: SocketAddr,
    /// Video sessions authenticated by the web server.
    pub inbox: SessionInbox,
    /// Camera shared with the Freenove video server.
    pub camera: Arc<SharedCamera>,
    /// Capture settings used if this session starts the camera.
    pub capture: CameraSettings,
    /// Highest number of images sent per second (ADR 0015 § 10: 15).
    pub max_frame_rate: u32,
    /// Clock of the session timers.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TrpVideoSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrpVideoSetup")
            .field("address", &self.address)
            .field("max_frame_rate", &self.max_frame_rate)
            .finish_non_exhaustive()
    }
}

/// The `remote-trp-video` thread: serves one video session at a time.
///
/// Adapter pattern (exit side): turns the `Camera` port (through a
/// [`SharedCamera`]) into TRP video pieces.
#[derive(Debug)]
pub struct TrpVideoServer {
    setup: TrpVideoSetup,
    config: TrpSessionConfig,
}

impl TrpVideoServer {
    /// Creates the server.
    #[must_use]
    pub fn new(setup: TrpVideoSetup, config: TrpSessionConfig) -> Self {
        Self { setup, config }
    }

    /// Runs the server on its own thread.
    ///
    /// # Errors
    /// [`RemoteError::Spawn`] if the thread cannot be created.
    pub fn spawn(self) -> Result<ServerHandle, RemoteError> {
        let address = self.setup.address;
        ServerHandle::spawn(NAME, address, move |stop| self.run(stop))
    }

    /// Serves sessions on the current thread until `stop` becomes `true`.
    pub fn run(&self, stop: &AtomicBool) {
        while !super::stopping(stop) {
            let mut next = self.setup.inbox.take_timeout(self.config.poll_interval);
            while let Some(new) = next.take() {
                next = self.serve(new, stop);
            }
        }
    }

    /// Time between two images.
    fn frame_period(&self) -> Duration {
        Duration::from_secs(1) / self.setup.max_frame_rate.max(1)
    }

    /// Serves one session; returns the session that replaced it, if any.
    fn serve(&self, new: NewSession, stop: &AtomicBool) -> Option<NewSession> {
        let NewSession {
            socket,
            peer,
            session,
            occupied: _occupied,
        } = new;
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
        // Held while the session lives: the camera keeps running for us even
        // if the Freenove video client leaves (and the reverse).
        let _camera_use = match self.setup.camera.acquire(&self.setup.capture) {
            Ok(camera_use) => camera_use,
            Err(error) => {
                tracing::warn!(%peer, %error, "camera start failed, closing the TRP video session");
                link.close(GoodbyeReason::Shutdown);
                return None;
            }
        };
        tracing::info!(%peer, "TRP video session open");
        let link_timeout = Duration::from_millis(u64::from(self.config.timing.link_timeout_ms));
        let period = self.frame_period();
        let mut last_frame_from_client = self.setup.clock.now();
        let mut next_image_at = self.setup.clock.now();
        let mut last_sequence = None;
        let mut image_number: u32 = 0;
        loop {
            if super::stopping(stop) {
                link.close(GoodbyeReason::Shutdown);
                return None;
            }
            if let Some(next) = self.setup.inbox.try_take() {
                tracing::info!(%peer, "TRP video session replaced");
                link.close(GoodbyeReason::Replaced);
                return Some(next);
            }
            match link.receive() {
                Received::Frame(frame) => {
                    last_frame_from_client = self.setup.clock.now();
                    match frame.message {
                        ClientMessage::Ping { client_ms } => {
                            // The video session does not follow the rover
                            // state: `Other`.
                            let pong = ServerMessage::Pong {
                                client_ms,
                                state: State::Other,
                            };
                            if link.send(pong).is_err() {
                                return None;
                            }
                        }
                        ClientMessage::Goodbye => {
                            link.close(GoodbyeReason::ClientRequest);
                            return None;
                        }
                        // The session lets nothing else through on the video
                        // channel.
                        _ => {}
                    }
                }
                Received::Nothing => {}
                Received::Closed => {
                    tracing::info!(%peer, "TRP video session closed by the client");
                    return None;
                }
                Received::Invalid(error) => {
                    tracing::warn!(%peer, %error, "invalid TRP video frame");
                    link.close(GoodbyeReason::ProtocolError);
                    return None;
                }
            }
            let now = self.setup.clock.now();
            if elapsed(last_frame_from_client, now) > link_timeout {
                link.close(GoodbyeReason::LinkTimeout);
                return None;
            }
            if now >= next_image_at {
                // Keep the cadence (no drift from the 20 ms polling), but
                // never schedule in the past after a slow send.
                next_image_at = later(next_image_at, period).max(now);
                let Some(frame) = self.setup.camera.latest_frame() else {
                    continue;
                };
                if last_sequence == Some(frame.sequence) {
                    continue;
                }
                last_sequence = Some(frame.sequence);
                image_number = image_number.wrapping_add(1);
                match video::split(image_number, &frame.data) {
                    Ok(pieces) => {
                        for piece in pieces {
                            if link.send(ServerMessage::Video(piece)).is_err() {
                                return None;
                            }
                        }
                    }
                    Err(error) => tracing::warn!(%error, "camera image not sent"),
                }
            }
        }
    }
}

/// `now + period`.
fn later(now: Timestamp, period: Duration) -> Timestamp {
    now.saturating_add(period)
}
