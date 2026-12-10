//! TRP sessions end to end: a real TLS + WebSocket client speaking TRP,
//! the web server, the session threads, and the test acting as the rover
//! (it reads the command queue and publishes events).

// The `ring` provider of rustls is deprecated (no post-quantum key
// exchange); it is the one the server uses (ADR 0015 note 17).
#![allow(deprecated)]

use std::net::TcpStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use terrarover_core::command::{Command, Request, RequestIds};
use terrarover_core::event::RoverEvent;
use terrarover_core::ports::{CameraSettings, Clock, MonotonicClock};
use terrarover_remote::trp::{
    TrpControlServer, TrpControlSetup, TrpSessionConfig, TrpVideoServer, TrpVideoSetup,
};
use terrarover_remote::web::{
    StaticSite, WebServer, WebServerConfig, WebSetup, session_queue, tls_config,
};
use terrarover_remote::{Pilot, RemoteArbiter, ServerHandle, SharedCamera};
use terrarover_sim::SimWorld;
use terrarover_trp::session::{ClientHandshake, ClientSession};
use terrarover_trp::video::Assembler;
use terrarover_trp::wire::{
    AckOutcome, Channel, ClientMessage, GoodbyeReason, Hello, Mode, Permille, ServerMessage,
    Verdict, VersionRange,
};
use terrarover_trp::{Psk, TrpError};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const TIMEOUT: Duration = Duration::from_secs(5);

type ClientTls = StreamOwned<ClientConnection, TcpStream>;

struct Rover {
    web: ServerHandle,
    _control: ServerHandle,
    _video: ServerHandle,
    commands: Receiver<Request>,
    events: SyncSender<RoverEvent>,
    arbiter: Arc<RemoteArbiter>,
    camera: Arc<SharedCamera>,
    client_tls: Arc<ClientConfig>,
}

fn psk() -> Psk {
    Psk::from_bytes([3; 32])
}

fn start() -> Rover {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();
    let clock = Arc::new(MonotonicClock::new()) as Arc<dyn Clock>;
    let (control_queue, control_inbox) = session_queue();
    let (video_queue, video_inbox) = session_queue();
    let web = WebServer::bind(
        "127.0.0.1:0",
        WebSetup {
            tls: tls_config(vec![certificate.clone()], key).unwrap(),
            psk: psk(),
            site: StaticSite::placeholder(),
            control: control_queue,
            video: video_queue,
            clock: Arc::clone(&clock),
        },
        WebServerConfig {
            poll_interval: Duration::from_millis(10),
            ..WebServerConfig::default()
        },
    )
    .unwrap()
    .spawn()
    .unwrap();
    let address = web.local_addr();
    let (command_tx, commands) = sync_channel(64);
    let (events, event_rx) = sync_channel(64);
    let arbiter = Arc::new(RemoteArbiter::new(
        Arc::clone(&clock),
        Duration::from_secs(30),
    ));
    let config = TrpSessionConfig::default();
    let control = TrpControlServer::new(
        TrpControlSetup {
            address,
            inbox: control_inbox,
            commands: command_tx,
            events: event_rx,
            arbiter: Arc::clone(&arbiter),
            ids: Arc::new(RequestIds::new()),
            clock: Arc::clone(&clock),
        },
        config,
    )
    .spawn()
    .unwrap();
    let world = SimWorld::builder().build();
    let camera = Arc::new(SharedCamera::new(world.camera()));
    let video = TrpVideoServer::new(
        TrpVideoSetup {
            address,
            inbox: video_inbox,
            camera: Arc::clone(&camera),
            capture: CameraSettings::default(),
            max_frame_rate: 15,
            clock,
        },
        config,
    )
    .spawn()
    .unwrap();

    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let client_tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    Rover {
        web,
        _control: control,
        _video: video,
        commands,
        events,
        arbiter,
        camera,
        client_tls: Arc::new(client_tls),
    }
}

/// A browser connected and welcomed.
struct Browser {
    socket: WebSocket<ClientTls>,
    session: ClientSession,
}

impl Browser {
    fn open(rover: &Rover, channel: Channel, takeover: bool) -> Result<Self, TrpError> {
        let host = format!("localhost:{}", rover.web.local_addr().port());
        let path = match channel {
            Channel::Control => "/trp/control",
            Channel::Video => "/trp/video",
        };
        let mut request = format!("wss://{host}{path}").into_client_request().unwrap();
        request
            .headers_mut()
            .insert("Origin", format!("https://{host}").parse().unwrap());
        let tcp = TcpStream::connect(rover.web.local_addr()).unwrap();
        tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
        let name = ServerName::try_from("localhost").unwrap();
        let connection = ClientConnection::new(Arc::clone(&rover.client_tls), name).unwrap();
        let (mut socket, _) =
            tungstenite::client(request, StreamOwned::new(connection, tcp)).unwrap();
        let (handshake, first) = ClientHandshake::start(&psk()).unwrap();
        socket.send(Message::binary(first)).unwrap();
        let answer = read_binary(&mut socket);
        let (awaiting, hello) = handshake.finish(
            &answer,
            Hello {
                versions: VersionRange::CURRENT,
                channel,
                takeover,
            },
        )?;
        socket.send(Message::binary(hello)).unwrap();
        let (session, _) = awaiting.receive(&read_binary(&mut socket))?;
        Ok(Self { socket, session })
    }

    fn send(&mut self, message: ClientMessage) -> u32 {
        let (seq, bytes) = self.session.send(message).unwrap();
        self.socket.send(Message::binary(bytes)).unwrap();
        seq
    }

    /// Next message accepted by `keep`, skipping the others.
    fn next(&mut self, keep: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            let frame = self
                .session
                .receive(&read_binary(&mut self.socket))
                .unwrap();
            if keep(&frame.message) {
                return frame.message;
            }
        }
        panic!("expected message not received");
    }
}

fn read_binary(socket: &mut WebSocket<ClientTls>) -> Vec<u8> {
    loop {
        match socket.read().unwrap() {
            Message::Binary(bytes) => return bytes.to_vec(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected message {other:?}"),
        }
    }
}

/// Next command queued for the rover, skipping the others until `want`.
fn wait_command(rover: &Rover, want: impl Fn(&Request) -> bool) -> Request {
    let deadline = Instant::now() + TIMEOUT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(request) = rover.commands.recv_timeout(left) {
            if want(&request) {
                return request;
            }
        }
    }
    panic!("expected command not queued");
}

/// Waits until `condition` holds (the server threads run on their own).
fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn power(value: i16) -> Permille {
    Permille::try_from(value).unwrap()
}

#[test]
fn control_session_drives_acknowledges_and_suspends_freenove() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Control, false).unwrap();
    // The session queued its own Stop first, and Freenove is suspended.
    let first = rover.commands.recv_timeout(TIMEOUT).unwrap();
    assert_eq!((first.id, first.command), (None, Command::Stop));
    assert_eq!(rover.arbiter.pilot(), Pilot::Trp);

    browser.send(ClientMessage::Drive {
        throttle: power(400),
        turn: power(0),
    });
    let drive = wait_command(&rover, |r| matches!(r.command, Command::Drive(_)));
    assert_eq!(drive.id, None, "drive orders are not correlated");

    let seq = browser.send(ClientMessage::SetMode(Mode::LineFollowing));
    let ack = browser.next(|m| matches!(m, ServerMessage::Ack { .. }));
    assert_eq!(
        ack,
        ServerMessage::Ack {
            seq,
            outcome: AckOutcome::Queued
        }
    );
    let request = wait_command(&rover, |r| matches!(r.command, Command::SetMode(_)));
    let id = request.id.expect("discrete orders are correlated");
    rover
        .events
        .send(RoverEvent::CommandOutcome { id, result: Ok(()) })
        .unwrap();
    let outcome = browser.next(|m| matches!(m, ServerMessage::Outcome { .. }));
    assert_eq!(
        outcome,
        ServerMessage::Outcome {
            seq,
            verdict: Verdict::Accepted
        }
    );

    browser.send(ClientMessage::Ping { client_ms: 77 });
    let pong = browser.next(|m| matches!(m, ServerMessage::Pong { .. }));
    assert!(matches!(pong, ServerMessage::Pong { client_ms: 77, .. }));
}

#[test]
fn dead_man_stops_the_rover_when_drive_orders_stop() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Control, false).unwrap();
    wait_command(&rover, |r| r.command == Command::Stop);
    browser.send(ClientMessage::Drive {
        throttle: power(600),
        turn: power(0),
    });
    wait_command(&rover, |r| matches!(r.command, Command::Drive(_)));
    // Heartbeat goes on, drive orders do not: Stop after ~300 ms.
    let started = Instant::now();
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(150));
        browser.send(ClientMessage::Ping { client_ms: 0 });
    }
    wait_command(&rover, |r| r.command == Command::Stop);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn silent_browser_loses_the_link_and_the_rover_stops() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Control, false).unwrap();
    wait_command(&rover, |r| r.command == Command::Stop);
    let started = Instant::now();
    // No frame at all: link timeout (1 s), then LinkLost from the guard.
    wait_command(&rover, |r| r.command == Command::LinkLost);
    assert!(started.elapsed() >= Duration::from_millis(900));
    let goodbye = browser.next(|m| matches!(m, ServerMessage::Goodbye(_)));
    assert_eq!(goodbye, ServerMessage::Goodbye(GoodbyeReason::LinkTimeout));
    // The lease is gone: Freenove waits for the resume delay.
    eventually("lease released", || {
        rover.arbiter.pilot() == Pilot::Resuming
    });
}

#[test]
fn client_goodbye_also_stops_the_rover() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Control, false).unwrap();
    wait_command(&rover, |r| r.command == Command::Stop);
    browser.send(ClientMessage::Goodbye);
    wait_command(&rover, |r| r.command == Command::LinkLost);
}

#[test]
fn takeover_replaces_the_session_and_keeps_freenove_suspended() {
    let rover = start();
    let mut first = Browser::open(&rover, Channel::Control, false).unwrap();
    wait_command(&rover, |r| r.command == Command::Stop);
    // Without takeover: busy.
    assert!(matches!(
        Browser::open(&rover, Channel::Control, false),
        Err(TrpError::Closed(GoodbyeReason::Busy))
    ));
    let mut second = Browser::open(&rover, Channel::Control, true).unwrap();
    let goodbye = first.next(|m| matches!(m, ServerMessage::Goodbye(_)));
    assert_eq!(goodbye, ServerMessage::Goodbye(GoodbyeReason::Replaced));
    // Old session: LinkLost; new one: its own Stop.
    wait_command(&rover, |r| r.command == Command::LinkLost);
    wait_command(&rover, |r| r.command == Command::Stop);
    assert_eq!(rover.arbiter.pilot(), Pilot::Trp);
    second.send(ClientMessage::Ping { client_ms: 1 });
    second.next(|m| matches!(m, ServerMessage::Pong { .. }));
}

#[test]
fn video_session_streams_camera_images() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Video, false).unwrap();
    let mut assembler = Assembler::new();
    let image = loop {
        let ServerMessage::Video(piece) = browser.next(|m| matches!(m, ServerMessage::Video(_)))
        else {
            unreachable!();
        };
        if let Some(image) = assembler.push(piece) {
            break image;
        }
    };
    // A JPEG from the simulated camera.
    assert_eq!(&image[..2], &[0xFF, 0xD8]);
    assert_eq!(rover.camera.user_count(), 1);
    // The video session never drives: no Stop, no lease.
    assert_eq!(rover.arbiter.pilot(), Pilot::Freenove);
    assert!(rover.commands.try_recv().is_err());

    browser.send(ClientMessage::Goodbye);
    eventually("camera released", || rover.camera.user_count() == 0);
}

#[test]
fn video_session_without_ping_times_out_and_releases_the_camera() {
    let rover = start();
    let mut browser = Browser::open(&rover, Channel::Video, false).unwrap();
    browser.next(|m| matches!(m, ServerMessage::Video(_)));
    // No Ping: closed after the link timeout (1 s).
    let goodbye = browser.next(|m| matches!(m, ServerMessage::Goodbye(_)));
    assert_eq!(goodbye, ServerMessage::Goodbye(GoodbyeReason::LinkTimeout));
    eventually("camera released", || rover.camera.user_count() == 0);
}

#[test]
fn video_takeover_replaces_the_session() {
    let rover = start();
    let mut first = Browser::open(&rover, Channel::Video, false).unwrap();
    first.next(|m| matches!(m, ServerMessage::Video(_)));
    let mut second = Browser::open(&rover, Channel::Video, true).unwrap();
    let goodbye = first.next(|m| matches!(m, ServerMessage::Goodbye(_)));
    assert_eq!(goodbye, ServerMessage::Goodbye(GoodbyeReason::Replaced));
    second.next(|m| matches!(m, ServerMessage::Video(_)));
    assert_eq!(rover.camera.user_count(), 1);
}
