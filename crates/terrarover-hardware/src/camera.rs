//! `Camera` adapter running `rpicam-vid` as a child process (ADR 0005).
//!
//! - `rpicam-vid` captures and encodes MJPEG on the GPU and writes it to its
//!   standard output; a `camera-reader` thread cuts the stream into JPEG
//!   images on the start/end markers (`FF D8` … `FF D9`, see
//!   [`MjpegSplitter`]) and keeps only the latest one.
//! - Stopping (`stop` and `Drop`): SIGTERM through `rustix` (safe API, no
//!   `unsafe` in this crate) so that `rpicam-vid` releases the sensor, a
//!   bounded wait (`stop_grace`), then SIGKILL and `wait` (no zombie).
//! - Unexpected exit: the latest frame is cleared, the event is logged and the
//!   process is restarted after an exponentially growing delay; the control
//!   loop is never involved.
//!
//! The argument list and the stream splitter are plain functions tested on
//! any platform; the process management needs the `linux` feature.

use std::path::PathBuf;
use std::time::Duration;

use terrarover_core::ports::{CameraSettings, PixelFormat, PortError};

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "rpicam-vid";

/// Configuration of `RpicamCamera`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct CameraConfig {
    /// Build the camera adapter at all.
    pub enabled: bool,
    /// Executable to run (`rpicam-vid`, formerly `libcamera-vid`).
    pub program: PathBuf,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Frames per second.
    pub frames_per_second: u32,
    /// Mirror horizontally (sensor orientation to be confirmed).
    pub horizontal_flip: bool,
    /// Mirror vertically (sensor orientation to be confirmed).
    pub vertical_flip: bool,
    /// Time left to `rpicam-vid` to exit after SIGTERM before SIGKILL.
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub stop_grace: Duration,
    /// First delay before restarting a process that exited unexpectedly.
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub restart_backoff_initial: Duration,
    /// Upper bound of the doubling restart delay.
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub restart_backoff_max: Duration,
    /// Larger "images" are discarded (corrupted stream guard), in bytes.
    pub max_frame_bytes: usize,
}

impl Default for CameraConfig {
    /// ADR 0005 values: 400 × 300 at 15 fps, 500 ms grace.
    fn default() -> Self {
        Self {
            enabled: true,
            program: PathBuf::from("rpicam-vid"),
            width: 400,
            height: 300,
            frames_per_second: 15,
            horizontal_flip: false,
            vertical_flip: false,
            stop_grace: Duration::from_millis(500),
            restart_backoff_initial: Duration::from_millis(500),
            restart_backoff_max: Duration::from_secs(10),
            max_frame_bytes: 1024 * 1024,
        }
    }
}

impl CameraConfig {
    /// Capture settings described by this configuration (MJPEG).
    #[must_use]
    pub fn settings(&self) -> CameraSettings {
        CameraSettings {
            width: self.width,
            height: self.height,
            frames_per_second: self.frames_per_second,
            format: PixelFormat::Mjpeg,
            horizontal_flip: self.horizontal_flip,
            vertical_flip: self.vertical_flip,
        }
    }
}

/// Command-line arguments of `rpicam-vid` for `settings`.
///
/// No preview window, infinite duration, MJPEG on stdout, output flushed
/// after every frame (lower latency through the pipe).
///
/// # Errors
/// [`PortError::InvalidData`] for a zero size or frame rate, or a pixel format
/// other than MJPEG: YUV 4:2:0 capture (ADR 0005, future vision mode) is not
/// implemented yet, because the stride padding of `rpicam-vid` raw output
/// still has to be checked on the target.
pub fn rpicam_args(settings: &CameraSettings) -> Result<Vec<String>, PortError> {
    if settings.width == 0 || settings.height == 0 || settings.frames_per_second == 0 {
        return Err(PortError::InvalidData {
            device: DEVICE,
            reason: "width, height and frame rate must be positive",
        });
    }
    if settings.format != PixelFormat::Mjpeg {
        return Err(PortError::InvalidData {
            device: DEVICE,
            reason: "only MJPEG capture is implemented",
        });
    }
    let mut args: Vec<String> = [
        "--nopreview",
        "--timeout",
        "0",
        "--codec",
        "mjpeg",
        "--flush",
        "--width",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.push(settings.width.to_string());
    args.push("--height".to_owned());
    args.push(settings.height.to_string());
    args.push("--framerate".to_owned());
    args.push(settings.frames_per_second.to_string());
    if settings.horizontal_flip {
        args.push("--hflip".to_owned());
    }
    if settings.vertical_flip {
        args.push("--vflip".to_owned());
    }
    args.push("--output".to_owned());
    args.push("-".to_owned());
    Ok(args)
}

/// Start-of-image marker.
const SOI: [u8; 2] = [0xFF, 0xD8];
/// End-of-image marker.
const EOI: [u8; 2] = [0xFF, 0xD9];

/// Cuts an MJPEG byte stream into JPEG images.
///
/// Inside the entropy-coded data of a JPEG, every `0xFF` byte is followed by
/// a stuffed `0x00`, so `FF D9` only appears as the real end-of-image marker
/// (`rpicam-vid` adds no embedded thumbnail). Bytes before a start marker are
/// dropped; an image growing beyond `max_frame_bytes` is discarded.
#[derive(Debug)]
pub struct MjpegSplitter {
    buffer: Vec<u8>,
    /// Offset from which to resume the end-marker search.
    scan_from: usize,
    max_frame_bytes: usize,
}

impl MjpegSplitter {
    /// Creates a splitter discarding images larger than `max_frame_bytes`.
    #[must_use]
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            scan_from: 0,
            max_frame_bytes,
        }
    }

    /// Appends `chunk` and calls `on_frame` for each complete image.
    pub fn push(&mut self, chunk: &[u8], mut on_frame: impl FnMut(&[u8])) {
        self.buffer.extend_from_slice(chunk);
        loop {
            if !self.buffer.starts_with(&SOI) {
                match find(&self.buffer, SOI, 0) {
                    Some(start) => {
                        self.buffer.drain(..start);
                    }
                    None => {
                        // Keep a trailing 0xFF: it may be the first half of
                        // a start marker split across two chunks.
                        let keep = usize::from(self.buffer.last() == Some(&0xFF));
                        let drop_len = self.buffer.len() - keep;
                        self.buffer.drain(..drop_len);
                        self.scan_from = 0;
                        return;
                    }
                }
                self.scan_from = 0;
            }
            // Resume one byte early in case the previous chunk ended on 0xFF.
            let from = self.scan_from.saturating_sub(1).max(SOI.len());
            match find(&self.buffer, EOI, from) {
                Some(end) => {
                    let len = end + EOI.len();
                    on_frame(&self.buffer[..len]);
                    self.buffer.drain(..len);
                    self.scan_from = 0;
                }
                None => {
                    if self.buffer.len() > self.max_frame_bytes {
                        tracing::warn!(
                            bytes = self.buffer.len(),
                            "camera image too large, discarded"
                        );
                        // Skip the start marker so that the search restarts
                        // at the next image.
                        self.buffer.drain(..SOI.len());
                        self.scan_from = 0;
                        continue;
                    }
                    self.scan_from = self.buffer.len();
                    return;
                }
            }
        }
    }
}

/// Position of the two-byte `marker` in `data`, searching from `from`.
fn find(data: &[u8], marker: [u8; 2], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(2)
        .position(|w| w == marker)
        .map(|p| p + from)
}

#[cfg(feature = "linux")]
pub use process::RpicamCamera;

#[cfg(feature = "linux")]
mod process {
    use std::io::Read;
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use rustix::process::{Pid, Signal, kill_process};
    use terrarover_core::ports::{Camera, CameraSettings, Clock, Frame, PortError};

    use super::{CameraConfig, DEVICE, MjpegSplitter, rpicam_args};
    use crate::error::io_failure;

    /// Size of one read from the pipe (a 400 × 300 JPEG is 15–30 KiB).
    const READ_CHUNK: usize = 16 * 1024;
    /// Polling period while waiting for the process to exit after SIGTERM.
    const EXIT_POLL: Duration = Duration::from_millis(10);

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        // A panicked reader thread must not make the camera impossible to stop.
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// State shared with the reader thread.
    struct Latest {
        frame: Mutex<Option<Frame>>,
        sequence: AtomicU64,
    }

    /// One capture session: the running process and its reader thread.
    struct Session {
        /// Dropping it tells the reader to stop (never sent on).
        stop_tx: mpsc::Sender<()>,
        child: Arc<Mutex<Option<Child>>>,
        reader: JoinHandle<()>,
    }

    /// Everything the reader thread needs to read and restart the process.
    struct ReaderContext {
        program: std::path::PathBuf,
        args: Vec<String>,
        settings: CameraSettings,
        config: CameraConfig,
        clock: Arc<dyn Clock>,
        latest: Arc<Latest>,
        child: Arc<Mutex<Option<Child>>>,
        stop_rx: mpsc::Receiver<()>,
    }

    /// [`Camera`] backed by an `rpicam-vid` child process.
    ///
    /// Adapter pattern, and RAII: dropping it stops the process cleanly
    /// (SIGTERM, bounded wait, then SIGKILL + wait); `Drop` never panics.
    pub struct RpicamCamera {
        config: CameraConfig,
        clock: Arc<dyn Clock>,
        latest: Arc<Latest>,
        session: Mutex<Option<Session>>,
    }

    impl std::fmt::Debug for RpicamCamera {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("RpicamCamera")
                .field("config", &self.config)
                .field("running", &lock(&self.session).is_some())
                .finish_non_exhaustive()
        }
    }

    impl RpicamCamera {
        /// Creates the adapter; no process runs until [`Camera::start`].
        /// `clock` timestamps the frames.
        #[must_use]
        pub fn new(config: CameraConfig, clock: Arc<dyn Clock>) -> Self {
            Self {
                config,
                clock,
                latest: Arc::new(Latest {
                    frame: Mutex::new(None),
                    sequence: AtomicU64::new(0),
                }),
                session: Mutex::new(None),
            }
        }

        fn stop_session(&self, session: Session) -> Result<(), PortError> {
            // 1. Tell the reader not to restart anything.
            drop(session.stop_tx);
            // 2. Take the current process (the reader may have replaced it)
            //    and terminate it: its stdout closes, the reader sees EOF.
            let child = lock(&session.child).take();
            let result = match child {
                Some(mut child) => terminate(&mut child, self.config.stop_grace)
                    .map_err(|error| io_failure(DEVICE, error)),
                None => Ok(()),
            };
            // 3. The reader exits once its pipe is closed.
            if session.reader.join().is_err() {
                tracing::error!("camera reader thread panicked");
            }
            *lock(&self.latest.frame) = None;
            result
        }
    }

    impl Camera for RpicamCamera {
        fn start(&self, settings: &CameraSettings) -> Result<(), PortError> {
            let args = rpicam_args(settings)?;
            let mut session = lock(&self.session);
            if let Some(previous) = session.take() {
                self.stop_session(previous)?;
            }
            let mut child = spawn(&self.config.program, &args)?;
            let stdout = child
                .stdout
                .take()
                .ok_or(PortError::Unavailable { device: DEVICE })?;
            let child = Arc::new(Mutex::new(Some(child)));
            let (stop_tx, stop_rx) = mpsc::channel();
            let context = ReaderContext {
                program: self.config.program.clone(),
                args,
                settings: settings.clone(),
                config: self.config.clone(),
                clock: Arc::clone(&self.clock),
                latest: Arc::clone(&self.latest),
                child: Arc::clone(&child),
                stop_rx,
            };
            let reader = thread::Builder::new()
                .name("camera-reader".to_owned())
                .spawn(move || run_reader(context, stdout))
                .map_err(|error| io_failure(DEVICE, error));
            let reader = match reader {
                Ok(reader) => reader,
                Err(error) => {
                    // Do not leave an orphan process behind.
                    if let Some(mut child) = lock(&child).take() {
                        let _ = terminate(&mut child, self.config.stop_grace);
                    }
                    return Err(error);
                }
            };
            *session = Some(Session {
                stop_tx,
                child,
                reader,
            });
            tracing::info!(?settings, "camera started");
            Ok(())
        }

        fn stop(&self) -> Result<(), PortError> {
            match lock(&self.session).take() {
                Some(session) => self.stop_session(session),
                None => Ok(()),
            }
        }

        fn latest_frame(&self) -> Option<Frame> {
            lock(&self.latest.frame).clone()
        }
    }

    impl Drop for RpicamCamera {
        fn drop(&mut self) {
            if let Err(error) = self.stop() {
                tracing::warn!(%error, "camera did not stop cleanly");
            }
        }
    }

    /// Starts `program args…` with stdout piped and stderr discarded.
    fn spawn(program: &std::path::Path, args: &[String]) -> Result<Child, PortError> {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // rpicam-vid logs to stderr continuously; an unread pipe would
            // eventually block it, so the output is discarded.
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| io_failure(DEVICE, error))
    }

    /// Stops `child`: SIGTERM, up to `grace` for it to exit, then SIGKILL and
    /// `wait`. Returns once the process is reaped.
    fn terminate(child: &mut Child, grace: Duration) -> std::io::Result<()> {
        // Never signal a reaped process: its PID may belong to someone else.
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        // The child is not reaped yet (at worst a zombie), so its PID cannot
        // have been reused.
        match kill_process(Pid::from_child(child), Signal::TERM) {
            Ok(()) => {
                let deadline = Instant::now() + grace;
                while Instant::now() < deadline {
                    if child.try_wait()?.is_some() {
                        return Ok(());
                    }
                    thread::sleep(EXIT_POLL);
                }
                tracing::warn!(?grace, "rpicam-vid ignored SIGTERM, killing it");
            }
            Err(error) => tracing::warn!(%error, "SIGTERM failed, killing rpicam-vid"),
        }
        child.kill()?;
        child.wait()?;
        Ok(())
    }

    /// Body of the `camera-reader` thread.
    fn run_reader(context: ReaderContext, stdout: ChildStdout) {
        let mut stdout = Some(stdout);
        let mut backoff = context.config.restart_backoff_initial;
        loop {
            let started = Instant::now();
            if let Some(pipe) = stdout.take() {
                pump(&context, pipe);
            }
            *lock(&context.latest.frame) = None;
            if matches!(context.stop_rx.try_recv(), Err(TryRecvError::Disconnected)) {
                return; // Normal stop.
            }
            // A process that ran long enough resets the restart delay.
            if started.elapsed() >= context.config.restart_backoff_max {
                backoff = context.config.restart_backoff_initial;
            }
            tracing::warn!(?backoff, "rpicam-vid exited unexpectedly, restarting");
            // Interruptible sleep: `stop` drops the sender.
            if !matches!(
                context.stop_rx.recv_timeout(backoff),
                Err(RecvTimeoutError::Timeout)
            ) {
                return;
            }
            backoff = (backoff * 2).min(context.config.restart_backoff_max);

            let mut slot = lock(&context.child);
            let Some(old) = slot.as_mut() else {
                return; // `stop` already took the process.
            };
            if let Err(error) = terminate(old, Duration::ZERO) {
                tracing::warn!(%error, "could not reap the previous rpicam-vid");
            }
            match spawn(&context.program, &context.args) {
                Ok(mut child) => {
                    stdout = child.stdout.take();
                    *slot = Some(child);
                }
                Err(error) => tracing::error!(%error, "cannot restart rpicam-vid"),
            }
        }
    }

    /// Reads `pipe` until end of file, publishing every complete image.
    fn pump(context: &ReaderContext, mut pipe: ChildStdout) {
        let mut splitter = MjpegSplitter::new(context.config.max_frame_bytes);
        let mut chunk = vec![0_u8; READ_CHUNK];
        loop {
            let read = match pipe.read(&mut chunk) {
                Ok(0) => return,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    tracing::warn!(%error, "camera pipe read failed");
                    return;
                }
            };
            splitter.push(&chunk[..read], |jpeg| {
                let sequence = context.latest.sequence.fetch_add(1, Ordering::Relaxed) + 1;
                let frame = Frame {
                    sequence,
                    captured_at: context.clock.now(),
                    width: context.settings.width,
                    height: context.settings.height,
                    format: context.settings.format,
                    data: Arc::from(jpeg),
                };
                // Replacing the previous frame drops it: at most two images
                // alive (this one and a clone held by a consumer).
                *lock(&context.latest.frame) = Some(frame);
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::path::{Path, PathBuf};

        use terrarover_core::ports::MonotonicClock;

        use super::*;

        fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn camera(program: PathBuf, stop_grace: Duration) -> RpicamCamera {
            let config = CameraConfig {
                program,
                stop_grace,
                restart_backoff_initial: Duration::from_millis(20),
                restart_backoff_max: Duration::from_millis(100),
                ..CameraConfig::default()
            };
            RpicamCamera::new(config, Arc::new(MonotonicClock::new()))
        }

        fn wait_for(camera: &RpicamCamera, predicate: impl Fn(&Frame) -> bool) -> Frame {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(frame) = camera.latest_frame().filter(|f| predicate(f)) {
                    return frame;
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("no matching frame within 5 s");
        }

        /// All process scenarios run in one test, after every script has
        /// been written: writing an executable while another test thread
        /// forks can make `exec` fail with ETXTBSY.
        #[test]
        fn process_lifecycle() {
            let dir =
                std::env::temp_dir().join(format!("terrarover-camera-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            // Two images, then wait (exec: SIGTERM reaches `sleep` directly).
            let well_behaved = script(
                &dir,
                "well_behaved.sh",
                r"printf 'junk\377\330one\377\331\377\330two\377\331'; exec sleep 30",
            );
            // Ignores SIGTERM: must be killed after the grace delay.
            let stubborn = script(
                &dir,
                "stubborn.sh",
                r"trap '' TERM; printf '\377\330x\377\331'; while :; do sleep 0.05; done",
            );
            // Exits 200 ms after one image (the image is cleared when the
            // process ends, so it must live long enough to be observed): must
            // be restarted.
            let short_lived = script(
                &dir,
                "short_lived.sh",
                r"printf '\377\330s\377\331'; sleep 0.2",
            );

            // Start, receive the last complete image, stop with SIGTERM.
            // Long grace: stopping well before it proves SIGTERM was enough.
            let cam = camera(well_behaved, Duration::from_secs(3));
            assert!(cam.latest_frame().is_none());
            cam.start(&cam.config.settings()).unwrap();
            let frame = wait_for(&cam, |f| f.sequence >= 2);
            assert_eq!(&*frame.data, b"\xFF\xD8two\xFF\xD9");
            assert_eq!((frame.width, frame.height), (400, 300));
            let begin = Instant::now();
            cam.stop().unwrap();
            assert!(
                begin.elapsed() < Duration::from_secs(1),
                "SIGTERM is enough"
            );
            assert!(cam.latest_frame().is_none());
            cam.stop().unwrap();

            // SIGTERM ignored: killed after the grace delay, from `Drop`.
            let cam = camera(stubborn, Duration::from_millis(200));
            cam.start(&cam.config.settings()).unwrap();
            wait_for(&cam, |_| true);
            let begin = Instant::now();
            drop(cam);
            assert!(begin.elapsed() >= Duration::from_millis(200));

            // Unexpected exits are followed by restarts.
            let cam = camera(short_lived, Duration::from_millis(200));
            cam.start(&cam.config.settings()).unwrap();
            wait_for(&cam, |f| f.sequence >= 3);
            cam.stop().unwrap();

            // Missing program.
            let cam = camera(dir.join("missing"), Duration::from_millis(200));
            assert!(matches!(
                cam.start(&cam.config.settings()),
                Err(PortError::Communication { .. })
            ));

            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(splitter: &mut MjpegSplitter, chunks: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for chunk in chunks {
            splitter.push(chunk, |f| frames.push(f.to_vec()));
        }
        frames
    }

    #[test]
    fn arguments_follow_adr_0005() {
        let mut settings = CameraConfig::default().settings();
        assert_eq!(
            rpicam_args(&settings).unwrap().join(" "),
            "--nopreview --timeout 0 --codec mjpeg --flush --width 400 --height 300 \
             --framerate 15 --output -"
        );
        settings.horizontal_flip = true;
        settings.vertical_flip = true;
        let args = rpicam_args(&settings).unwrap();
        assert!(args.contains(&"--hflip".to_owned()) && args.contains(&"--vflip".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn unsupported_settings_are_rejected() {
        let mut settings = CameraConfig::default().settings();
        settings.format = PixelFormat::Yuv420;
        assert!(matches!(
            rpicam_args(&settings),
            Err(PortError::InvalidData { .. })
        ));
        settings.format = PixelFormat::Mjpeg;
        settings.frames_per_second = 0;
        assert!(rpicam_args(&settings).is_err());
    }

    #[test]
    fn splits_images_across_chunks() {
        let mut splitter = MjpegSplitter::new(1024);
        let frames = collect(
            &mut splitter,
            &[
                b"garbage\xFF",
                b"\xD8ab\xFF",
                b"\xD9\xFF\xD8c",
                b"d\xFF\xD9\xFF\xD8e",
            ],
        );
        assert_eq!(
            frames,
            [
                b"\xFF\xD8ab\xFF\xD9".to_vec(),
                b"\xFF\xD8cd\xFF\xD9".to_vec()
            ]
        );
        // The pending start of the third image is kept.
        let frames = collect(&mut splitter, &[b"\xFF\xD9"]);
        assert_eq!(frames, [b"\xFF\xD8e\xFF\xD9".to_vec()]);
    }

    #[test]
    fn oversized_images_are_dropped() {
        let mut splitter = MjpegSplitter::new(8);
        let frames = collect(
            &mut splitter,
            &[
                b"\xFF\xD8too long for the limit",
                b"\xFF\xD9\xFF\xD8ok\xFF\xD9",
            ],
        );
        assert_eq!(frames, [b"\xFF\xD8ok\xFF\xD9".to_vec()]);
    }
}
