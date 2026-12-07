//! Command server over real TCP sockets on 127.0.0.1 (port chosen by the system).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use std::sync::Arc;
use terrarover_core::command::{Command, DriveCommand, ModeKind, Request};
use terrarover_core::event::{RoverEvent, Telemetry};
use terrarover_core::ports::WheelSpeeds;
use terrarover_core::state::RoverState;
use terrarover_core::units::{Distance, Speed, Timestamp, Voltage};

use terrarover_remote::freenove::{CommandServerConfig, FreenoveRemoteServer};
use terrarover_remote::{RemoteArbiter, ServerHandle};
use terrarover_sim::ManualClock;

/// Generous bound for anything the server must do "soon".
const TIMEOUT: Duration = Duration::from_secs(5);

struct Fixture {
    handle: ServerHandle,
    commands: Receiver<Request>,
    events: SyncSender<RoverEvent>,
}

fn start(config: CommandServerConfig) -> Fixture {
    start_arbitrated(config, Arc::default())
}

fn start_arbitrated(config: CommandServerConfig, arbiter: Arc<RemoteArbiter>) -> Fixture {
    let (command_tx, commands) = sync_channel(16);
    let (events, event_rx) = sync_channel(16);
    let server = FreenoveRemoteServer::bind("127.0.0.1:0", config)
        .unwrap()
        .with_arbiter(arbiter);
    let handle = server.spawn(command_tx, event_rx).unwrap();
    Fixture {
        handle,
        commands,
        events,
    }
}

fn fast_config() -> CommandServerConfig {
    CommandServerConfig {
        poll_interval: Duration::from_millis(10),
        ..CommandServerConfig::default()
    }
}

fn connect(fixture: &Fixture) -> TcpStream {
    let stream = TcpStream::connect(fixture.handle.local_addr()).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream
}

/// Next command; the Freenove client never waits for an outcome, so every
/// request must be anonymous (ADR 0016).
fn next_command(fixture: &Fixture) -> Command {
    let request = fixture
        .commands
        .recv_timeout(TIMEOUT)
        .expect("no command received in time");
    assert_eq!(request.id, None, "Freenove requests carry no identifier");
    request.command
}

fn telemetry() -> RoverEvent {
    RoverEvent::Telemetry(Telemetry {
        at: Timestamp::default(),
        state: RoverState::Idle,
        battery: Some(Voltage::from_millivolts(7_600)),
        distance: Some(Some(Distance::from_cm(42))),
        line: None,
        light: None,
        wheels: WheelSpeeds::STOPPED,
    })
}

#[test]
fn commands_are_parsed_and_forwarded() {
    let fixture = start(fast_config());
    let mut client = connect(&fixture);
    client
        .write_all(b"CMD_MOTOR#4095#4095#4095#4095\nCMD_MODE#three\r\nCMD_BUZ")
        .unwrap();
    client.flush().unwrap();
    assert_eq!(
        next_command(&fixture),
        Command::Drive(DriveCommand::Wheels(WheelSpeeds::sides(
            Speed::FULL_FORWARD,
            Speed::FULL_FORWARD
        )))
    );
    assert_eq!(
        next_command(&fixture),
        Command::SetMode(ModeKind::ObstacleAvoidance)
    );
    // The end of the line arrives in a second packet.
    std::thread::sleep(Duration::from_millis(30));
    client.write_all(b"ZER#1\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(true));
}

#[test]
fn invalid_lines_are_ignored_and_the_connection_survives() {
    let fixture = start(CommandServerConfig {
        max_line_bytes: 32,
        ..fast_config()
    });
    let mut client = connect(&fixture);
    let garbage = vec![b'x'; 200];
    client.write_all(&garbage).unwrap();
    client
        .write_all(b"\nCMD_NOPE\nCMD_MOTOR#9999#0#0#0\n\xff\nCMD_MOTOR#0#0#0#0\n")
        .unwrap();
    assert_eq!(next_command(&fixture), Command::Stop);
    assert!(fixture.commands.try_recv().is_err());
}

#[test]
fn disconnection_sends_link_lost() {
    let fixture = start(fast_config());
    let mut client = connect(&fixture);
    client.write_all(b"CMD_MODE#1\n").unwrap();
    assert_eq!(
        next_command(&fixture),
        Command::SetMode(ModeKind::LightFollowing)
    );
    drop(client);
    assert_eq!(next_command(&fixture), Command::LinkLost);
    // A new client can connect afterwards.
    let mut client = connect(&fixture);
    client.write_all(b"CMD_BUZZER#0\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(false));
}

#[test]
fn silent_client_is_dropped_after_the_idle_timeout() {
    let fixture = start(CommandServerConfig {
        idle_timeout: Some(Duration::from_millis(100)),
        ..fast_config()
    });
    let mut client = connect(&fixture);
    let started = Instant::now();
    assert_eq!(next_command(&fixture), Command::LinkLost);
    assert!(started.elapsed() >= Duration::from_millis(100));
    // The server closed the socket.
    let mut buffer = [0_u8; 8];
    assert_eq!(client.read(&mut buffer).unwrap_or(0), 0);
}

#[test]
fn telemetry_is_sent_back_on_request() {
    let fixture = start(fast_config());
    let client = connect(&fixture);
    let mut writer = client.try_clone().unwrap();
    let mut reader = BufReader::new(client);
    writer.write_all(b"CMD_POWER\nCMD_SONIC#1\n").unwrap();
    // The requests produce no command; wait until the server has read them
    // by round-tripping an ordinary command.
    writer.write_all(b"CMD_BUZZER#0\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(false));

    fixture.events.send(telemetry()).unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "CMD_POWER#7.60\n");
    line.clear();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "CMD_SONIC#42.00\n");

    // The power report was a one-shot answer; the distance keeps coming.
    fixture.events.send(telemetry()).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, "CMD_SONIC#42.00\n");
}

#[test]
fn second_client_is_refused_while_one_is_served() {
    let fixture = start(fast_config());
    let mut first = connect(&fixture);
    first.write_all(b"CMD_BUZZER#1\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(true));

    let mut second = connect(&fixture);
    let mut buffer = [0_u8; 8];
    // Closed by the server without any data.
    assert_eq!(second.read(&mut buffer).unwrap_or(0), 0);

    first.write_all(b"CMD_BUZZER#0\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(false));
}

#[test]
fn stop_is_prompt_with_and_without_client() {
    let fixture = start(fast_config());
    let started = Instant::now();
    fixture.handle.join().unwrap();
    assert!(started.elapsed() < TIMEOUT);

    let fixture = start(fast_config());
    let mut client = connect(&fixture);
    // Make sure the client is being served before stopping.
    client.write_all(b"CMD_BUZZER#1\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(true));
    fixture.handle.request_stop();
    // The connected client is reported lost when the server stops.
    assert_eq!(next_command(&fixture), Command::LinkLost);
    let started = Instant::now();
    fixture.handle.join().unwrap();
    assert!(started.elapsed() < TIMEOUT);
}

#[test]
fn bind_reports_an_address_in_use() {
    let fixture = start(fast_config());
    let address = fixture.handle.local_addr();
    let error = FreenoveRemoteServer::bind(address, fast_config()).unwrap_err();
    assert!(error.to_string().contains(&address.to_string()));
}

/// Reads until the server closes the connection; fails if it does not close
/// it before the read timeout.
fn wait_closed(stream: &mut TcpStream) {
    let mut rest = Vec::new();
    let started = Instant::now();
    let result = stream.read_to_end(&mut rest);
    // End of stream, or a reset: both mean "closed". A timeout does not.
    let timed_out = matches!(
        &result,
        Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    );
    assert!(
        !timed_out && started.elapsed() < TIMEOUT,
        "connection not closed"
    );
}

#[test]
fn trp_session_suspends_freenove_until_the_resume_delay() {
    let clock = Arc::new(ManualClock::new());
    let arbiter = Arc::new(RemoteArbiter::new(
        Arc::clone(&clock) as Arc<dyn terrarover_core::ports::Clock>,
        Duration::from_secs(30),
    ));
    let fixture = start_arbitrated(fast_config(), Arc::clone(&arbiter));
    let mut client = connect(&fixture);
    client.write_all(b"CMD_BUZZER#1\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(true));

    // A TRP session opens: the Freenove client is closed without `LinkLost`
    // (the TRP adapter queues its own `Stop`).
    let lease = arbiter.enter_trp();
    wait_closed(&mut client);
    // New clients are refused while the session lasts…
    let mut refused = connect(&fixture);
    wait_closed(&mut refused);
    // …and during the resume delay after it.
    drop(lease);
    clock.advance(Duration::from_secs(29));
    let mut refused = connect(&fixture);
    wait_closed(&mut refused);
    assert!(
        fixture.commands.try_recv().is_err(),
        "no command, no LinkLost"
    );

    // Delay elapsed: Freenove clients are served again.
    clock.advance(Duration::from_secs(1));
    let mut client = connect(&fixture);
    client.write_all(b"CMD_BUZZER#0\n").unwrap();
    assert_eq!(next_command(&fixture), Command::SetBuzzer(false));
}
