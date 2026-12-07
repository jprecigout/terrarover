//! Video server over real TCP sockets on 127.0.0.1 (port chosen by the system).

use std::io::Read;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use terrarover_core::ports::{Camera, CameraSettings, Frame, PixelFormat, PortError};
use terrarover_core::units::Timestamp;
use terrarover_remote::freenove::{VideoServer, VideoServerConfig};
use terrarover_remote::{RemoteArbiter, SharedCamera};
use terrarover_sim::SimWorld;

const TIMEOUT: Duration = Duration::from_secs(5);

fn config() -> VideoServerConfig {
    VideoServerConfig {
        max_frame_rate: 100,
        poll_interval: Duration::from_millis(10),
        ..VideoServerConfig::default()
    }
}

fn shared(camera: Arc<impl Camera + 'static>) -> Arc<SharedCamera> {
    Arc::new(SharedCamera::new(camera))
}

fn connect(server: &terrarover_remote::ServerHandle) -> TcpStream {
    let stream = TcpStream::connect(server.local_addr()).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream
}

/// Reads one length-prefixed frame.
fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header).unwrap();
    let mut data = vec![0_u8; u32::from_le_bytes(header) as usize];
    stream.read_exact(&mut data).unwrap();
    data
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "condition not met in time");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn simulated_camera_frames_are_length_prefixed() {
    let world = SimWorld::builder().build();
    let camera = world.camera();
    let server = VideoServer::bind("127.0.0.1:0", shared(camera.clone()), config())
        .unwrap()
        .spawn()
        .unwrap();
    assert!(!camera.is_running());

    let mut client = connect(&server);
    for _ in 0..3 {
        assert_eq!(read_frame(&mut client), [0xFF, 0xD8, 0xFF, 0xD9]);
    }
    // Started on connection, stopped once the client leaves.
    assert!(camera.is_running());
    drop(client);
    wait_until(|| !camera.is_running());
    server.join().unwrap();
}

/// Camera whose frame only changes when the test says so.
#[derive(Default)]
struct StillCamera {
    frame: Mutex<Option<Frame>>,
    polls: AtomicU64,
    starts: AtomicU32,
    stops: AtomicU32,
}

impl StillCamera {
    fn show(&self, sequence: u64, data: &[u8]) {
        *self.frame.lock().unwrap() = Some(Frame {
            sequence,
            captured_at: Timestamp::default(),
            width: 1,
            height: 1,
            format: PixelFormat::Mjpeg,
            data: Arc::from(data),
        });
    }
}

impl Camera for StillCamera {
    fn start(&self, _settings: &CameraSettings) -> Result<(), PortError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<(), PortError> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn latest_frame(&self) -> Option<Frame> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        self.frame.lock().unwrap().clone()
    }
}

#[test]
fn the_same_frame_is_never_sent_twice() {
    let camera = Arc::new(StillCamera::default());
    camera.show(1, b"first");
    let server = VideoServer::bind("127.0.0.1:0", shared(camera.clone()), config())
        .unwrap()
        .spawn()
        .unwrap();
    let mut client = connect(&server);
    assert_eq!(read_frame(&mut client), b"first");

    // Let the server poll the unchanged frame many times.
    let polls = camera.polls.load(Ordering::SeqCst);
    wait_until(|| camera.polls.load(Ordering::SeqCst) > polls + 5);
    camera.show(2, b"second frame");
    // The next bytes on the wire are the second frame, not a repeat.
    assert_eq!(read_frame(&mut client), b"second frame");
    assert_eq!(camera.starts.load(Ordering::SeqCst), 1);
    drop(client);
    wait_until(|| camera.stops.load(Ordering::SeqCst) == 1);
}

#[test]
fn frame_rate_is_capped() {
    let world = SimWorld::builder().build();
    let server = VideoServer::bind(
        "127.0.0.1:0",
        shared(world.camera()),
        VideoServerConfig {
            max_frame_rate: 20,
            ..config()
        },
    )
    .unwrap()
    .spawn()
    .unwrap();
    let mut client = connect(&server);
    read_frame(&mut client);
    let started = Instant::now();
    for _ in 0..5 {
        read_frame(&mut client);
    }
    // 5 frames at ≤ 20 fps take at least 4 periods of 50 ms (margin for the
    // first period, which may already be under way).
    assert!(started.elapsed() >= Duration::from_millis(200));
}

#[test]
fn camera_left_alone_without_capture_settings() {
    let camera = Arc::new(StillCamera::default());
    camera.show(7, b"x");
    let server = VideoServer::bind(
        "127.0.0.1:0",
        shared(camera.clone()),
        VideoServerConfig {
            capture: None,
            ..config()
        },
    )
    .unwrap()
    .spawn()
    .unwrap();
    let mut client = connect(&server);
    assert_eq!(read_frame(&mut client), b"x");
    drop(client);
    let started = Instant::now();
    server.join().unwrap();
    assert!(started.elapsed() < TIMEOUT);
    assert_eq!(camera.starts.load(Ordering::SeqCst), 0);
    assert_eq!(camera.stops.load(Ordering::SeqCst), 0);
}

#[test]
fn stop_is_prompt_while_streaming() {
    let world = SimWorld::builder().build();
    let server = VideoServer::bind("127.0.0.1:0", shared(world.camera()), config())
        .unwrap()
        .spawn()
        .unwrap();
    let mut client = connect(&server);
    read_frame(&mut client);
    let started = Instant::now();
    server.join().unwrap();
    assert!(started.elapsed() < TIMEOUT);
}

#[test]
fn trp_session_closes_the_client_but_keeps_the_shared_camera() {
    let world = SimWorld::builder().build();
    let camera = world.camera();
    let shared_camera = shared(camera.clone());
    let arbiter = Arc::new(RemoteArbiter::default());
    let server = VideoServer::bind("127.0.0.1:0", Arc::clone(&shared_camera), config())
        .unwrap()
        .with_arbiter(Arc::clone(&arbiter))
        .spawn()
        .unwrap();
    let mut client = connect(&server);
    read_frame(&mut client);

    // The TRP video session also uses the camera, then the TRP session opens.
    let trp_use = shared_camera.acquire(&CameraSettings::default()).unwrap();
    let _lease = arbiter.enter_trp();
    let mut rest = Vec::new();
    // The Freenove client is closed (end of stream, maybe after a last
    // frame); a read timeout would fail the `unwrap`.
    client.read_to_end(&mut rest).unwrap();
    wait_until(|| shared_camera.user_count() == 1);
    assert!(camera.is_running(), "the TRP session still watches");

    // New Freenove clients are refused while TRP is active.
    let mut refused = connect(&server);
    let mut nothing = Vec::new();
    // Closed at once (end of stream), not a read timeout.
    assert_eq!(refused.read_to_end(&mut nothing).unwrap(), 0);

    drop(trp_use);
    assert!(!camera.is_running());
}
