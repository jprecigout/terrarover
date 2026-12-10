//! Whole runtime in simulation with the browser client enabled (`[trp]`):
//! a real TLS + WebSocket client speaking TRP drives the simulated motors
//! (ADR 0015, step 6 of its plan).

mod common;

use std::io::Read;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::{ClientTls, Running, Secrets, TIMEOUT, all_wheels, connect_wss, start, wait_until};
use terrarover::runtime::Runtime;
use terrarover::sim::compose;
use terrarover_core::state::RoverState;
use terrarover_sim::WheelOutput;
use terrarover_trp::session::{ClientHandshake, ClientSession};
use terrarover_trp::wire::{Channel, ClientMessage, Hello, Permille, VersionRange};
use tungstenite::{Message, WebSocket};

/// Opens a TRP control session as a browser would.
fn browser(running: &Running, secrets: &Secrets) -> (WebSocket<ClientTls>, ClientSession) {
    let mut socket = connect_wss(running.web_addr(), "/trp/control", &secrets.certificate);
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
