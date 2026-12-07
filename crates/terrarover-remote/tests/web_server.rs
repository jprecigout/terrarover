//! HTTPS / WebSocket server over real TLS on 127.0.0.1, with a self-signed
//! certificate generated for the test and a real TRP client
//! (`terrarover-trp`).

// The `ring` provider of rustls is deprecated (no post-quantum key
// exchange); it is the one the server uses (ADR 0015 note 17).
#![allow(deprecated)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use terrarover_core::ports::Clock;
use terrarover_remote::ServerHandle;
use terrarover_remote::web::{
    SessionInbox, StaticSite, WebServer, WebServerConfig, WebSetup, session_queue, tls_config,
};
use terrarover_sim::ManualClock;
use terrarover_trp::session::{ClientAwaitingWelcome, ClientHandshake};
use terrarover_trp::wire::{Channel, GoodbyeReason, Hello, Timing, VersionRange};
use terrarover_trp::{Psk, TrpError};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const TIMEOUT: Duration = Duration::from_secs(5);

type ClientTls = StreamOwned<ClientConnection, TcpStream>;

/// Whole-connection deadline of the server in these tests.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);

struct Fixture {
    server: ServerHandle,
    clock: Arc<ManualClock>,
    control: SessionInbox,
    video: SessionInbox,
    client_tls: Arc<ClientConfig>,
}

fn psk(byte: u8) -> Psk {
    Psk::from_bytes([byte; 32])
}

fn start() -> Fixture {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();
    let (control_queue, control) = session_queue();
    let (video_queue, video) = session_queue();
    let clock = Arc::new(ManualClock::new());
    let setup = WebSetup {
        tls: tls_config(vec![certificate.clone()], key).unwrap(),
        psk: psk(1),
        site: StaticSite::placeholder(),
        control: control_queue,
        video: video_queue,
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
    };
    let config = WebServerConfig {
        poll_interval: Duration::from_millis(10),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        ..WebServerConfig::default()
    };
    let server = WebServer::bind("127.0.0.1:0", setup, config)
        .unwrap()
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
    Fixture {
        server,
        clock,
        control,
        video,
        client_tls: Arc::new(client_tls),
    }
}

fn tls(fixture: &Fixture) -> std::io::Result<ClientTls> {
    let tcp = TcpStream::connect(fixture.server.local_addr())?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    let name = ServerName::try_from("localhost").unwrap();
    let connection = ClientConnection::new(Arc::clone(&fixture.client_tls), name).unwrap();
    let mut stream = StreamOwned::new(connection, tcp);
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(stream)
}

fn host(fixture: &Fixture) -> String {
    format!("localhost:{}", fixture.server.local_addr().port())
}

/// Opens a WebSocket on `path` with the given `Origin`.
fn websocket(
    fixture: &Fixture,
    path: &str,
    origin: &str,
) -> Result<WebSocket<ClientTls>, tungstenite::Error> {
    let mut request = format!("wss://{}{path}", host(fixture))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Origin", origin.parse().unwrap());
    let stream = tls(fixture)?;
    tungstenite::client(request, stream)
        .map(|(socket, _)| socket)
        .map_err(|error| match error {
            tungstenite::HandshakeError::Failure(error) => error,
            tungstenite::HandshakeError::Interrupted(_) => {
                tungstenite::Error::Io(std::io::ErrorKind::WouldBlock.into())
            }
        })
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

/// Runs the client side up to the `Hello`.
fn hello(
    socket: &mut WebSocket<ClientTls>,
    key: &Psk,
    channel: Channel,
    takeover: bool,
) -> ClientAwaitingWelcome {
    let (handshake, first) = ClientHandshake::start(key).unwrap();
    socket.send(Message::binary(first)).unwrap();
    let answer = read_binary(socket);
    let (awaiting, hello) = handshake
        .finish(
            &answer,
            Hello {
                versions: VersionRange::CURRENT,
                channel,
                takeover,
            },
        )
        .unwrap();
    socket.send(Message::binary(hello)).unwrap();
    awaiting
}

fn origin(fixture: &Fixture) -> String {
    format!("https://{}", host(fixture))
}

#[test]
fn pilot_page_is_served_over_https() {
    let fixture = start();
    let mut stream = tls(&fixture).unwrap();
    write!(stream, "GET / HTTP/1.1\r\nHost: {}\r\n\r\n", host(&fixture)).unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains("Content-Security-Policy"));
    assert!(response.contains("TerraRover"));
}

#[test]
fn authenticated_control_session_is_handed_over() {
    let fixture = start();
    let mut socket = websocket(&fixture, "/trp/control", &origin(&fixture)).unwrap();
    let awaiting = hello(&mut socket, &psk(1), Channel::Control, false);

    // The session thread (step 5) takes the session and welcomes it.
    let new = fixture
        .control
        .take_timeout(TIMEOUT)
        .expect("no session handed over");
    assert_eq!(new.session.hello().channel, Channel::Control);
    assert!(fixture.video.try_take().is_none());
    let mut server_socket = new.socket;
    let (_, welcome) = new.session.welcome(Timing::default()).unwrap();
    server_socket.send(Message::binary(welcome)).unwrap();

    let (session, welcome) = awaiting.receive(&read_binary(&mut socket)).unwrap();
    assert_eq!(welcome.version, session.version());
}

#[test]
fn busy_channel_refuses_without_takeover_and_stays_busy_after_one() {
    let fixture = start();
    // A first video session, taken and kept by the session thread.
    let mut first = websocket(&fixture, "/trp/video", &origin(&fixture)).unwrap();
    let _first_awaiting = hello(&mut first, &psk(1), Channel::Video, false);
    let old = fixture.video.take_timeout(TIMEOUT).unwrap();

    // Without takeover: Busy.
    let mut socket = websocket(&fixture, "/trp/video", &origin(&fixture)).unwrap();
    let awaiting = hello(&mut socket, &psk(1), Channel::Video, false);
    assert!(matches!(
        awaiting.receive(&read_binary(&mut socket)),
        Err(TrpError::Closed(GoodbyeReason::Busy))
    ));

    // With takeover: handed over; the session thread then drops the old one.
    let mut socket = websocket(&fixture, "/trp/video", &origin(&fixture)).unwrap();
    let _awaiting = hello(&mut socket, &psk(1), Channel::Video, true);
    let new = fixture.video.take_timeout(TIMEOUT).unwrap();
    drop(old);

    // The channel is still busy (the new session lives): Busy again.
    let mut socket = websocket(&fixture, "/trp/video", &origin(&fixture)).unwrap();
    let awaiting = hello(&mut socket, &psk(1), Channel::Video, false);
    assert!(matches!(
        awaiting.receive(&read_binary(&mut socket)),
        Err(TrpError::Closed(GoodbyeReason::Busy))
    ));
    drop(new);
}

#[test]
fn hello_must_match_the_path() {
    let fixture = start();
    let mut socket = websocket(&fixture, "/trp/video", &origin(&fixture)).unwrap();
    let awaiting = hello(&mut socket, &psk(1), Channel::Control, false);
    assert!(matches!(
        awaiting.receive(&read_binary(&mut socket)),
        Err(TrpError::Closed(GoodbyeReason::ProtocolError))
    ));
    assert!(fixture.control.try_take().is_none());
}

#[test]
fn wrong_key_closes_and_delays_the_next_attempt() {
    let fixture = start();
    let mut socket = websocket(&fixture, "/trp/control", &origin(&fixture)).unwrap();
    let (_, first) = ClientHandshake::start(&psk(9)).unwrap();
    socket.send(Message::binary(first)).unwrap();
    // No answer: the connection is closed.
    assert!(!matches!(socket.read(), Ok(Message::Binary(_))));
    assert!(fixture.control.try_take().is_none());
    // The address now waits: the next connection is closed before TLS…
    assert!(tls(&fixture).is_err());
    // …until the delay (1 s after a first failure) has elapsed.
    fixture.clock.advance(Duration::from_secs(1));
    assert!(tls(&fixture).is_ok());
}

#[test]
fn text_instead_of_noise_is_a_failure() {
    let fixture = start();
    let mut socket = websocket(&fixture, "/trp/control", &origin(&fixture)).unwrap();
    socket.send(Message::text("hello")).unwrap();
    assert!(!matches!(socket.read(), Ok(Message::Binary(_))));
    assert!(tls(&fixture).is_err(), "the address must wait");
}

/// Sends `bytes` one at a time, `gap` apart, until the server closes.
fn trickle(stream: &mut TcpStream, bytes: &[u8], gap: Duration) {
    for byte in bytes.iter().cycle().take(200) {
        if stream.write_all(&[*byte]).is_err() {
            return;
        }
        std::thread::sleep(gap);
    }
}

/// Asserts that the server closed the connection by its deadline, and that
/// another client is served right after.
fn assert_cut_in_time(fixture: &Fixture, started: Instant) {
    assert!(
        started.elapsed() < HANDSHAKE_TIMEOUT + Duration::from_millis(1_500),
        "held for {:?}",
        started.elapsed()
    );
    assert!(tls(fixture).is_ok(), "the next client must be served");
}

#[test]
fn slow_tls_client_is_cut_at_the_deadline() {
    let fixture = start();
    let mut tcp = TcpStream::connect(fixture.server.local_addr()).unwrap();
    let started = Instant::now();
    // Start of a TLS ClientHello record, one byte every 100 ms.
    trickle(
        &mut tcp,
        &[0x16, 0x03, 0x01, 0x02, 0x00],
        Duration::from_millis(100),
    );
    assert_cut_in_time(&fixture, started);
}

#[test]
fn slow_http_head_is_cut_at_the_deadline() {
    let fixture = start();
    let mut stream = tls(&fixture).unwrap();
    let started = Instant::now();
    for byte in b"GET / HTTP/1.1\r\nX-Slow: ".iter().cycle().take(200) {
        if stream
            .write_all(&[*byte])
            .and_then(|()| stream.flush())
            .is_err()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_cut_in_time(&fixture, started);
}

#[test]
fn oversized_head_is_refused() {
    let fixture = start();
    let mut stream = tls(&fixture).unwrap();
    let padding = "a".repeat(10 * 1024);
    let _ = write!(stream, "GET / HTTP/1.1\r\nX-Big: {padding}\r\n\r\n");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    assert!(!response.contains("200 OK"));
}

#[test]
fn foreign_origin_is_refused() {
    let fixture = start();
    let error = websocket(&fixture, "/trp/control", "https://evil.example").unwrap_err();
    assert!(
        matches!(&error, tungstenite::Error::Http(response) if response.status() == 403),
        "{error:?}"
    );
}
