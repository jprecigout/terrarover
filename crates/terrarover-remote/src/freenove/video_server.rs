//! Video server of the Freenove protocol (port 8000).
//!
//! Wire format (Freenove `Server/main.py`, `threading_video_send`, and
//! `Client/Video.py`, `streaming`): every JPEG frame is preceded by its length
//! as an unsigned 32-bit **little-endian** integer (`struct.pack('<I', n)`);
//! nothing else is exchanged and the client never writes on this socket.
//!
//! One thread (`remote-video`, ADR 0003) serves one client at a time. Like the
//! reference server, the camera is started when a client connects and stopped
//! when it leaves, so that `rpicam-vid` only runs while somebody watches; the
//! camera is a [`SharedCamera`], so it keeps running if the TRP video session
//! still uses it. While a TRP session is open, the client is closed and new
//! ones are refused ([`RemoteArbiter`], ADR 0015 § 7).
//! Frames are polled with [`Camera::latest_frame`](terrarover_core::ports::Camera::latest_frame) (never blocking), sent at
//! most at `max_frame_rate`, and a frame is never sent twice (its
//! [`Frame::sequence`](terrarover_core::ports::Frame::sequence) is compared
//! with the last one sent).

use std::fmt::Display;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use terrarover_core::ports::CameraSettings;

use crate::arbiter::RemoteArbiter;
use crate::camera::SharedCamera;

use super::{
    RemoteError, ServerHandle, bind_listener, is_timeout, prepare_stream, reject_extra_clients,
};

/// Thread name, also used in log records.
const NAME: &str = "remote-video";

/// Settings of the video server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoServerConfig {
    /// Highest number of frames sent per second (≥ 1); the camera itself
    /// usually produces fewer (15 fps, ADR 0005).
    pub max_frame_rate: u32,
    /// Longest wait between two checks of the stop flag and of new frames
    /// when no client is connected.
    pub poll_interval: Duration,
    /// Longest time one frame write may block before the client is dropped.
    pub write_timeout: Duration,
    /// Capture settings used to start the camera when a client connects;
    /// `None` leaves the camera alone (started and stopped by its owner).
    pub capture: Option<CameraSettings>,
}

impl Default for VideoServerConfig {
    fn default() -> Self {
        Self {
            max_frame_rate: 30,
            poll_interval: Duration::from_millis(50),
            write_timeout: Duration::from_secs(1),
            capture: Some(CameraSettings::default()),
        }
    }
}

/// Streams the latest camera frame to the Freenove client.
///
/// Adapter pattern: turns the `Camera` port (through a [`SharedCamera`]) into
/// the Freenove video stream.
pub struct VideoServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    camera: Arc<SharedCamera>,
    config: VideoServerConfig,
    /// Suspends the server while a TRP session is open.
    arbiter: Arc<RemoteArbiter>,
}

impl std::fmt::Debug for VideoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoServer")
            .field("local_addr", &self.local_addr)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl VideoServer {
    /// Binds the listening socket on `address` (use port 0 to let the
    /// system choose).
    ///
    /// # Errors
    /// [`RemoteError::Bind`] if the address is invalid or in use,
    /// [`RemoteError::Socket`] if the socket cannot be configured.
    pub fn bind(
        address: impl Display,
        camera: Arc<SharedCamera>,
        config: VideoServerConfig,
    ) -> Result<Self, RemoteError> {
        let listener = bind_listener(&address.to_string())?;
        let local_addr = listener.local_addr().map_err(RemoteError::Socket)?;
        Ok(Self {
            listener,
            local_addr,
            camera,
            config,
            arbiter: Arc::default(),
        })
    }

    /// Shares `arbiter` with the TRP adapter: while a TRP session is open
    /// (and during the resume delay), the client is closed and new ones are
    /// refused. Without it, the server is always open.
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
    pub fn spawn(self) -> Result<ServerHandle, RemoteError> {
        let local_addr = self.local_addr;
        ServerHandle::spawn(NAME, local_addr, move |stop| self.run(stop))
    }

    /// Serves clients on the current thread until `stop` becomes `true`.
    pub fn run(&self, stop: &AtomicBool) {
        tracing::info!(address = %self.local_addr, "video server listening");
        while !stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, peer)) if !self.arbiter.freenove_allowed() => {
                    tracing::info!(%peer, "video client refused: a TRP session is open");
                    drop(stream);
                }
                Ok((stream, peer)) => self.serve(stream, peer, stop),
                Err(error) if is_timeout(&error) => std::thread::sleep(self.config.poll_interval),
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    std::thread::sleep(self.config.poll_interval);
                }
            }
        }
        tracing::info!("video server stopped");
    }

    /// Streams to one client until it leaves, fails, or a stop is requested.
    fn serve(&self, mut stream: TcpStream, peer: SocketAddr, stop: &AtomicBool) {
        if let Err(error) = prepare_stream(&stream)
            .and_then(|()| stream.set_write_timeout(Some(self.config.write_timeout)))
        {
            tracing::warn!(%peer, %error, "cannot configure video socket");
            return;
        }
        // Held while streaming; dropping it stops the camera if nobody else
        // (the TRP video session) uses it.
        let _camera_use = match &self.config.capture {
            Some(settings) => match self.camera.acquire(settings) {
                Ok(camera_use) => Some(camera_use),
                Err(error) => {
                    tracing::warn!(%peer, %error, "camera start failed, closing the video client");
                    return;
                }
            },
            None => None,
        };
        tracing::info!(%peer, "video client connected");
        self.stream_frames(&mut stream, peer, stop);
    }

    fn stream_frames(&self, stream: &mut TcpStream, peer: SocketAddr, stop: &AtomicBool) {
        // Frame period derived from the rate cap; at least 1 frame per second.
        let period = Duration::from_secs(1) / self.config.max_frame_rate.max(1);
        let mut last_sequence = None;
        let mut packet = Vec::new();
        let mut next_frame = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            reject_extra_clients(&self.listener, NAME);
            if !self.arbiter.freenove_allowed() {
                tracing::info!(%peer, "video client closed: a TRP session is open");
                return;
            }
            let now = Instant::now();
            if now >= next_frame {
                // Fixed cadence; after a slow write, restart from now
                // instead of sending a burst to catch up.
                next_frame = (next_frame + period).max(now);
                if let Some(frame) = self.camera.latest_frame() {
                    if last_sequence != Some(frame.sequence) {
                        let Ok(length) = u32::try_from(frame.data.len()) else {
                            tracing::warn!(bytes = frame.data.len(), "frame too large, skipped");
                            continue;
                        };
                        // One write per frame: header and data in the same
                        // segment when possible (Nagle is disabled).
                        packet.clear();
                        packet.extend_from_slice(&length.to_le_bytes());
                        packet.extend_from_slice(&frame.data);
                        if let Err(error) = stream.write_all(&packet) {
                            tracing::info!(%peer, %error, "video client gone");
                            return;
                        }
                        last_sequence = Some(frame.sequence);
                    }
                }
            }
            // Waiting by reading doubles as disconnection detection: the
            // client never writes, so `Ok(0)` means it closed the socket.
            let wait = next_frame
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_millis(1), self.config.poll_interval);
            if !wait_for_close(stream, wait) {
                tracing::info!(%peer, "video client disconnected");
                return;
            }
        }
    }
}

/// Waits up to `wait` for data or end of stream; returns `false` once the
/// peer has closed the connection (or the socket failed).
fn wait_for_close(stream: &mut TcpStream, wait: Duration) -> bool {
    if stream.set_read_timeout(Some(wait)).is_err() {
        return false;
    }
    let mut sink = [0_u8; 64];
    match stream.read(&mut sink) {
        Ok(0) => false,
        // Unexpected data is discarded.
        Ok(_) => true,
        Err(error) => is_timeout(&error),
    }
}
