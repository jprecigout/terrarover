//! Shared harness of the end-to-end TRP tests: the whole runtime in
//! simulation (`run --sim`) with the browser client enabled (`[trp]`), its
//! secrets in a private temporary directory, and a TLS + WebSocket
//! connection made as a browser would (ADR 0015, steps 6 and 8 of its plan).

// Each test binary uses a different subset of helpers.
#![allow(dead_code)]
// The `ring` provider of rustls is deprecated (no post-quantum key
// exchange); it is the one the server uses (ADR 0015 note 17).
#![allow(deprecated)]

pub mod native;

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_pki_types::{CertificateDer, ServerName};
use terrarover::config::Config;
use terrarover::runtime::Runtime;
use terrarover::secrets::{generate_psk, write_psk};
use terrarover::sim::{ClockPump, compose};
use terrarover_sim::{EventRecorder, SimWorld, WheelOutput};
use terrarover_trp::Psk;
use tungstenite::WebSocket;
use tungstenite::client::IntoClientRequest;

/// Longest wait of any step of a test.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// TLS stream of a client.
pub type ClientTls = StreamOwned<ClientConnection, TcpStream>;

/// Secrets of one test, in a private temporary directory removed on drop.
pub struct Secrets {
    pub dir: PathBuf,
    pub certificate: CertificateDer<'static>,
    pub psk: Psk,
}

impl Secrets {
    /// Creates a self-signed certificate for `localhost`, its private key
    /// and a PSK, with the permissions the runtime demands.
    pub fn new(name: &str) -> Self {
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

    /// Configuration with every server on an ephemeral loopback port and
    /// TRP enabled with these secrets. The command timeout of the core is
    /// raised to 30 s, so that only the TRP delays stop the rover.
    pub fn config(&self) -> Config {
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

/// The runtime in simulation, with the handles a test inspects.
pub struct Running {
    pub runtime: Runtime,
    pub world: SimWorld,
    pub recorder: EventRecorder,
    pub _pump: ClockPump,
}

impl Running {
    /// Address of the HTTPS server.
    pub fn web_addr(&self) -> SocketAddr {
        self.runtime.web_addr().expect("web server running")
    }
}

/// Starts the simulated composition with `config`.
///
/// # Errors
/// The runtime refuses to start (secrets, addresses).
pub fn start(config: &Config) -> anyhow::Result<Running> {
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

/// Waits until `condition` holds, for [`TIMEOUT`] at most.
///
/// # Panics
/// On timeout, naming `what`.
pub fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether every simulated wheel satisfies `predicate`.
pub fn all_wheels(world: &SimWorld, predicate: impl Fn(WheelOutput) -> bool) -> bool {
    world.board().wheels.into_iter().all(predicate)
}

/// Every wheel powered forward.
pub fn driven_forward(world: &SimWorld) -> bool {
    all_wheels(
        world,
        |w| matches!(w, WheelOutput::Driven(speed) if speed.ratio() > 0.0),
    )
}

/// No wheel powered (braked or coasting).
pub fn wheels_stopped(world: &SimWorld) -> bool {
    all_wheels(world, |w| !matches!(w, WheelOutput::Driven(_)))
}

/// Opens a secure WebSocket to `path` of the rover at `address`, as a
/// browser on `https://localhost:<port>/` would: certificate checked against
/// `certificate`, `Origin` header of the page. Reads block for
/// [`TIMEOUT`] at most.
///
/// # Panics
/// If the TLS or WebSocket opening fails.
pub fn connect_wss(
    address: SocketAddr,
    path: &str,
    certificate: &CertificateDer<'static>,
) -> WebSocket<ClientTls> {
    let host = format!("localhost:{}", address.port());
    let mut request = format!("wss://{host}{path}").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Origin", format!("https://{host}").parse().unwrap());
    let mut roots = RootCertStore::empty();
    roots.add(certificate.clone()).unwrap();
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
    let (socket, _) = tungstenite::client(request, StreamOwned::new(connection, tcp)).unwrap();
    socket
}
