//! Camera port: settings, frames and the shared video source trait.

use std::sync::Arc;

use super::PortError;
use crate::units::Timestamp;

/// Encoding of a camera frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    /// One JPEG image per frame.
    Mjpeg,
    /// Planar YUV 4:2:0 (the Y plane is a ready-to-use grayscale image).
    Yuv420,
}

/// Requested capture settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraSettings {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Target frame rate, in frames per second.
    pub frames_per_second: u32,
    /// Output encoding.
    pub format: PixelFormat,
    /// Mirror horizontally.
    pub horizontal_flip: bool,
    /// Mirror vertically.
    pub vertical_flip: bool,
}

impl Default for CameraSettings {
    /// Streaming defaults chosen in ADR 0005: MJPEG 400 × 300 at 15 fps.
    fn default() -> Self {
        Self {
            width: 400,
            height: 300,
            frames_per_second: 15,
            format: PixelFormat::Mjpeg,
            horizontal_flip: false,
            vertical_flip: false,
        }
    }
}

/// Captured image. Cloning is cheap: pixel data is shared.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Monotonically increasing frame number, used to detect dropped frames.
    pub sequence: u64,
    /// Capture time according to the rover clock.
    pub captured_at: Timestamp,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Encoding of `data`.
    pub format: PixelFormat,
    /// Encoded bytes.
    pub data: Arc<[u8]>,
}

/// Video source keeping only the most recent frame (bounded memory).
///
/// Methods take `&self` so that one camera can be shared between threads
/// (e.g. video streaming and a future vision mode) behind an `Arc`.
pub trait Camera: Send + Sync {
    /// Starts capturing with `settings`, restarting the capture if already running.
    ///
    /// # Errors
    /// Returns [`PortError`] if the capture could not be started.
    fn start(&self, settings: &CameraSettings) -> Result<(), PortError>;

    /// Stops capturing and releases the sensor.
    ///
    /// # Errors
    /// Returns [`PortError`] if the capture could not be stopped cleanly.
    fn stop(&self) -> Result<(), PortError>;

    /// Returns the most recent frame without blocking, or `None` if none was captured yet.
    fn latest_frame(&self) -> Option<Frame>;
}
