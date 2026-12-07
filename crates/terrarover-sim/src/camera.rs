//! Simulated camera producing tiny synthetic frames.

use std::sync::{Arc, Mutex, PoisonError};

use terrarover_core::ports::{Camera, CameraSettings, Clock, Frame, PortError};

use crate::clock::ManualClock;
use crate::fault::FaultInjector;

#[derive(Debug, Default)]
struct CameraState {
    settings: Option<CameraSettings>,
    sequence: u64,
}

/// Simulated [`Camera`]: while started, every call to `latest_frame` returns
/// a new frame (sequence + 1) holding a minimal JPEG marker pair
/// (`FFD8` … `FFD9`), stamped with the world clock.
///
/// Adapter pattern.
#[derive(Debug)]
pub struct SimCamera {
    clock: Arc<ManualClock>,
    state: Mutex<CameraState>,
    faults: FaultInjector,
}

impl SimCamera {
    /// Minimal JPEG payload: start-of-image and end-of-image markers.
    const PAYLOAD: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xD9];

    pub(crate) fn new(clock: Arc<ManualClock>) -> Self {
        Self {
            clock,
            state: Mutex::default(),
            faults: FaultInjector::new(),
        }
    }

    /// Returns `true` while capturing.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.lock().settings.is_some()
    }

    /// Fault injector of this adapter.
    #[must_use]
    pub fn faults(&self) -> &FaultInjector {
        &self.faults
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CameraState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Camera for SimCamera {
    fn start(&self, settings: &CameraSettings) -> Result<(), PortError> {
        self.faults.check("sim-camera")?;
        self.lock().settings = Some(settings.clone());
        Ok(())
    }

    fn stop(&self) -> Result<(), PortError> {
        self.faults.check("sim-camera")?;
        self.lock().settings = None;
        Ok(())
    }

    fn latest_frame(&self) -> Option<Frame> {
        let mut state = self.lock();
        let settings = state.settings.clone()?;
        state.sequence += 1;
        Some(Frame {
            sequence: state.sequence,
            captured_at: self.clock.now(),
            width: settings.width,
            height: settings.height,
            format: settings.format,
            data: Arc::from(Self::PAYLOAD.as_slice()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_only_while_running() {
        let camera = SimCamera::new(Arc::new(ManualClock::new()));
        assert!(camera.latest_frame().is_none());
        camera.start(&CameraSettings::default()).unwrap();
        assert!(camera.is_running());
        let a = camera.latest_frame().unwrap();
        let b = camera.latest_frame().unwrap();
        assert_eq!(b.sequence, a.sequence + 1);
        assert_eq!(a.width, 400);
        assert_eq!(&a.data[..2], &[0xFF, 0xD8]);
        camera.stop().unwrap();
        assert!(camera.latest_frame().is_none());
    }
}
