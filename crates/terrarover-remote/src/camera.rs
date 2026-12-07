//! Camera shared by the video servers (Freenove and TRP, ADR 0015 § 8).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use terrarover_core::ports::{Camera, CameraSettings, Frame, PortError};

/// Camera shared by several video servers (Freenove and TRP).
///
/// The camera runs while at least one [`CameraUse`] exists: the first user
/// starts it, the last one stops it. Without this count, the Freenove video
/// server closed by the arbiter would stop the camera that the TRP video
/// session has just started (ADR 0015 § 8).
pub struct SharedCamera {
    camera: Arc<dyn Camera>,
    users: Mutex<usize>,
}

impl std::fmt::Debug for SharedCamera {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCamera")
            // `try_lock`: never wait for a camera start in progress.
            .field("users", &self.users.try_lock().map(|users| *users).ok())
            .finish_non_exhaustive()
    }
}

impl SharedCamera {
    /// Wraps the camera port.
    #[must_use]
    pub fn new(camera: Arc<dyn Camera>) -> Self {
        Self {
            camera,
            users: Mutex::new(0),
        }
    }

    /// Registers one more user; starts the camera with `settings` if it was
    /// stopped. Later users share the running capture (their settings are
    /// ignored).
    ///
    /// May wait for a concurrent start or stop of the camera (bounded by the
    /// camera adapter, e.g. `camera.stop_grace` for `rpicam-vid`).
    ///
    /// # Errors
    /// The error of [`Camera::start`] for the first user; no use is
    /// registered then.
    pub fn acquire(self: &Arc<Self>, settings: &CameraSettings) -> Result<CameraUse, PortError> {
        let mut users = self.users();
        if *users == 0 {
            // Started under the lock: a concurrent release cannot stop the
            // camera between this start and the count update. The other video
            // server may wait meanwhile (spawning `rpicam-vid`); it only
            // touches the count when a client connects or leaves.
            self.camera.start(settings)?;
        }
        *users += 1;
        Ok(CameraUse {
            shared: Arc::clone(self),
        })
    }

    /// Latest frame of the camera (never blocks).
    #[must_use]
    pub fn latest_frame(&self) -> Option<Frame> {
        self.camera.latest_frame()
    }

    /// Number of current users.
    #[must_use]
    pub fn user_count(&self) -> usize {
        *self.users()
    }

    fn release(&self) {
        let mut users = self.users();
        *users = users.saturating_sub(1);
        if *users == 0 {
            if let Err(error) = self.camera.stop() {
                tracing::warn!(%error, "camera stop failed");
            }
        }
    }

    /// Locks the count; a poisoned lock is recovered (plain integer).
    fn users(&self) -> MutexGuard<'_, usize> {
        self.users.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One user of a [`SharedCamera`]; releases it when dropped (RAII pattern),
/// stopping the camera if it was the last user.
#[derive(Debug)]
pub struct CameraUse {
    shared: Arc<SharedCamera>,
}

impl Drop for CameraUse {
    fn drop(&mut self) {
        self.shared.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct CountingCamera {
        starts: AtomicUsize,
        stops: AtomicUsize,
        fail_start: AtomicBool,
    }

    impl Camera for CountingCamera {
        fn start(&self, _settings: &CameraSettings) -> Result<(), PortError> {
            if self.fail_start.load(Ordering::SeqCst) {
                return Err(PortError::Unavailable { device: "camera" });
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&self) -> Result<(), PortError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn latest_frame(&self) -> Option<Frame> {
            None
        }
    }

    #[test]
    fn camera_runs_while_at_least_one_user_holds_it() {
        let camera = Arc::new(CountingCamera::default());
        let shared = Arc::new(SharedCamera::new(Arc::clone(&camera) as Arc<dyn Camera>));
        let settings = CameraSettings::default();

        let freenove = shared.acquire(&settings).unwrap();
        let trp = shared.acquire(&settings).unwrap();
        assert_eq!(camera.starts.load(Ordering::SeqCst), 1);
        assert_eq!(shared.user_count(), 2);

        // The Freenove client is closed: the camera keeps running for TRP.
        drop(freenove);
        assert_eq!(camera.stops.load(Ordering::SeqCst), 0);
        drop(trp);
        assert_eq!(camera.stops.load(Ordering::SeqCst), 1);
        assert_eq!(shared.user_count(), 0);
    }

    #[test]
    fn failed_start_registers_no_user() {
        let camera = Arc::new(CountingCamera::default());
        camera.fail_start.store(true, Ordering::SeqCst);
        let shared = Arc::new(SharedCamera::new(Arc::clone(&camera) as Arc<dyn Camera>));
        assert!(shared.acquire(&CameraSettings::default()).is_err());
        assert_eq!(shared.user_count(), 0);
        assert_eq!(camera.stops.load(Ordering::SeqCst), 0);
    }
}
