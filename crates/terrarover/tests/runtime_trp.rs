//! Whole runtime in simulation with the browser client enabled (`[trp]`):
//! a real TLS + WebSocket client speaking TRP drives the simulated motors
//! (ADR 0015, step 6 of its plan).

// The `ring` provider of rustls is deprecated (no post-quantum key
// exchange); it is the one the server uses (ADR 0015 note 17).
#![allow(deprecated)]

use std::io::Read;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_pki_types::{CertificateDer, ServerName};
use terrarover::config::Config;
use terrarover::runtime::Runtime;
use terrarover::secrets::{generate_psk, write_psk};
use terrarover::sim::{ClockPump, compose};
use terrarover_core::state::RoverState;
use terrarover_sim::{EventRecorder, SimWorld, WheelOutput};
use terrarover_trp::Psk;
use terrarover_trp::session::{ClientHandshake, ClientSession};
use terrarover_trp::wire::{Channel, ClientMessage, Hello, Permille, VersionRange};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const TIMEOUT: Duration = Duration::from_secs(5);

type ClientTls = StreamOwned<ClientConnection, TcpStream>;

/// Secrets of one test, in a private temporary directory.
struct Secrets {
    dir: PathBuf,
    certificate: CertificateDer<'static>,
    psk: Psk,
}

impl Secrets {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("terrarover-trp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Secrets must sit in a folder only its owner can modify.
        #[cfg(unix)]
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        std::fs::write(dir.join("cert.pem"), certified.cert.pem()).unwrap();
        // The private key is a secret: written with mode 600, like the PSK.
        write_private(&dir.join("key.pem"), &certified.signing_key.serialize_pem());
        let psk = generate_psk().unwrap();
        write_psk(&dir.join("trp.key"), &psk, false).unwrap();
        Self {
            certificate: CertificateDer::from(certified.cert.der().to_vec()),
            dir,
            psk,
        }
    }

    fn config(&self) -> Config {
        let mut config = Config::default();
        config.remote.command_address = "127.0.0.1:0".parse().unwrap();
        config.remote.video_address = "127.0.0.1:0".parse().unwrap();
        config.rover.safety.command_timeout = Duration::from_secs(30);
        config.trp.enabled = true;
        config.trp.psk_file = self.dir.join("trp.key");
        config.trp.web.address = "127.0.0.1:0".parse().unwrap();
        config.trp.web.cert_file = self.dir.join("cert.pem");
        config.trp.web.key_file = self.dir.join("key.pem");
        config
    }
}

impl Drop for Secrets {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_private(path: &Path, text: &str) {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

struct Running {
    runtime: Runtime,
    world: SimWorld,
    recorder: EventRecorder,
    _pump: ClockPump,
}

fn start(config: &Config) -> anyhow::Result<Running> {
    let mut composition = compose()?;
    let recorder = EventRecorder::new();
    composition.parts.observers.push(Box::new(recorder.clone()));
    let world = composition.world;
    let runtime = Runtime::start(composition.parts, config)?;
    Ok(Running {
        runtime,
        world,
        recorder,
        _pump: composition.clock_pump,
    })
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn all_wheels(world: &SimWorld, predicate: impl Fn(WheelOutput) -> bool) -> bool {
    world.board().wheels.into_iter().all(predicate)
}

/// Opens a TRP control session as a browser would.
fn browser(running: &Running, secrets: &Secrets) -> (WebSocket<ClientTls>, ClientSession) {
    let address = running.runtime.web_addr().expect("web server running");
    let host = format!("localhost:{}", address.port());
    let mut request = format!("wss://{host}/trp/control")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Origin", format!("https://{host}").parse().unwrap());
    let mut roots = RootCertStore::empty();
    roots.add(secrets.certificate.clone()).unwrap();
    let tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let tcp = TcpStream::connect(address).unwrap();
    tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
    let connection =
        ClientConnection::new(Arc::new(tls), ServerName::try_from("localhost").unwrap()).unwrap();
    let (mut socket, _) = tungstenite::client(request, StreamOwned::new(connection, tcp)).unwrap();
    let (handshake, first) = ClientHandshake::start(&secrets.psk).unwrap();
    socket.send(Message::binary(first)).unwrap();
    let answer = read_binary(&mut socket);
    let (awaiting, hello) = handshake
        .finish(
            &answer,
            Hello {
                versions: VersionRange::CURRENT,
                channel: Channel::Control,
                takeover: false,
            },
        )
        .unwrap();
    socket.send(Message::binary(hello)).unwrap();
    let (session, _) = awaiting.receive(&read_binary(&mut socket)).unwrap();
    (socket, session)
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

fn send(socket: &mut WebSocket<ClientTls>, session: &mut ClientSession, message: ClientMessage) {
    let (_, bytes) = session.send(message).unwrap();
    socket.send(Message::binary(bytes)).unwrap();
}

#[test]
fn browser_drives_the_rover_and_a_lost_link_stops_it() {
    let secrets = Secrets::new("drive");
    let running = start(&secrets.config()).unwrap();
    let (mut socket, mut session) = browser(&running, &secrets);

    // Freenove is suspended while the browser drives: its clients are closed.
    let mut freenove = TcpStream::connect(running.runtime.command_addr().unwrap()).unwrap();
    freenove.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut buffer = [0_u8; 16];
    // Closed at once: end of stream or reset, never a read timeout.
    let closed = match freenove.read(&mut buffer) {
        Ok(read) => read == 0,
        Err(error) => error.kind() == std::io::ErrorKind::ConnectionReset,
    };
    assert!(closed, "the Freenove client must be closed");

    // Drive forward, repeated like a browser holding the key.
    let throttle = Permille::try_from(500).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while !all_wheels(
        &running.world,
        |w| matches!(w, WheelOutput::Driven(speed) if speed.ratio() > 0.0),
    ) {
        assert!(Instant::now() < deadline, "wheels not driven");
        send(
            &mut socket,
            &mut session,
            ClientMessage::Drive {
                throttle,
                turn: Permille::ZERO,
            },
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        running
            .recorder
            .states()
            .contains(&RoverState::Active(terrarover_core::ModeKind::Manual))
    );

    // The browser vanishes without a word: dead-man, then link timeout.
    drop(socket);
    wait_until("rover back to idle", || {
        running.recorder.states().last() == Some(&RoverState::Idle)
    });
    wait_until("wheels stopped", || {
        all_wheels(&running.world, |w| !matches!(w, WheelOutput::Driven(_)))
    });
    running.runtime.shutdown().unwrap();
}

#[cfg(unix)]
#[test]
fn readable_key_stops_the_start_up_with_the_outputs_cut() {
    use std::os::unix::fs::PermissionsExt;
    let secrets = Secrets::new("open-key");
    std::fs::set_permissions(
        secrets.dir.join("trp.key"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let mut composition = compose().unwrap();
    composition.parts.observers.clear();
    let world = composition.world;
    let Err(error) = Runtime::start(composition.parts, &secrets.config()) else {
        panic!("start-up must fail");
    };
    assert!(format!("{error:#}").contains("chmod 600"), "{error:#}");
    assert!(world.emergency_stop().cut_count() >= 1, "outputs cut");
    drop(composition.clock_pump);
}
