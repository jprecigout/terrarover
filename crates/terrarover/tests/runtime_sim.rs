//! Whole runtime in simulation: threads, TCP servers on 127.0.0.1 (ports
//! chosen by the system), simulated hardware following real time.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use terrarover::config::Config;
use terrarover::runtime::Runtime;
use terrarover::sim::{ClockPump, compose};
use terrarover_core::command::{Command, DriveCommand, Request, RequestIds};
use terrarover_core::event::RoverEvent;
use terrarover_core::ports::{Drivetrain, PortError, WheelSpeeds};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_core::units::Speed;
use terrarover_sim::{EventRecorder, SimWorld, WheelOutput};

/// Generous bound for anything that must happen "soon"; never reached when
/// the test passes.
const TIMEOUT: Duration = Duration::from_secs(5);

struct Running {
    runtime: Runtime,
    world: SimWorld,
    recorder: EventRecorder,
    // Dropped after the runtime (field order).
    _pump: ClockPump,
}

fn config() -> Config {
    let mut config = Config::default();
    config.remote.command_address = "127.0.0.1:0".parse().unwrap();
    config.remote.video_address = "127.0.0.1:0".parse().unwrap();
    // Long enough that only the events under test stop the rover.
    config.rover.safety.command_timeout = Duration::from_secs(30);
    config
}

fn start_with(wrap: impl FnOnce(Box<dyn Drivetrain>) -> Box<dyn Drivetrain>) -> Running {
    let mut composition = compose().unwrap();
    let recorder = EventRecorder::new();
    composition.parts.observers.push(Box::new(recorder.clone()));
    let drivetrain = std::mem::replace(
        &mut composition.parts.rover.drivetrain,
        Box::new(NullDrivetrain),
    );
    composition.parts.rover.drivetrain = wrap(drivetrain);
    let runtime = Runtime::start(composition.parts, &config()).unwrap();
    Running {
        runtime,
        world: composition.world,
        recorder,
        _pump: composition.clock_pump,
    }
}

fn start() -> Running {
    start_with(|drivetrain| drivetrain)
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream
}

fn all_wheels(world: &SimWorld, predicate: impl Fn(WheelOutput) -> bool) -> bool {
    world.board().wheels.into_iter().all(predicate)
}

fn driven_forward(output: WheelOutput) -> bool {
    matches!(output, WheelOutput::Driven(speed) if speed.ratio() > 0.0)
}

#[test]
fn tcp_command_drives_the_simulated_motors_and_shutdown_stops_everything() {
    let running = start();
    let command_addr = running.runtime.command_addr().unwrap();
    let mut client = connect(command_addr);
    client
        .write_all(b"CMD_MOTOR#2000#2000#2000#2000\n")
        .unwrap();
    wait_until("wheels driven forward", || {
        all_wheels(&running.world, driven_forward)
    });
    assert_eq!(
        running.recorder.states().first(),
        Some(&RoverState::Active(terrarover_core::ModeKind::Manual))
    );

    let started = Instant::now();
    running.runtime.shutdown().unwrap();
    assert!(started.elapsed() < TIMEOUT);

    // Safe-stop sequence, then final cut-off of every output.
    assert!(
        running
            .recorder
            .states()
            .contains(&RoverState::ShuttingDown)
    );
    assert!(running.world.emergency_stop().cut_count() >= 1);
    assert!(all_wheels(&running.world, |w| w == WheelOutput::Coasting));
    // The network threads are gone: the client sees the end of the stream
    // and nobody listens any more.
    let mut buffer = [0_u8; 64];
    let mut eof = false;
    while let Ok(read) = client.read(&mut buffer) {
        if read == 0 {
            eof = true;
            break;
        }
    }
    assert!(eof);
    assert!(TcpStream::connect(command_addr).is_err());
}

#[test]
fn disconnection_stops_the_rover() {
    let running = start();
    let mut client = connect(running.runtime.command_addr().unwrap());
    client
        .write_all(b"CMD_MOTOR#2000#2000#2000#2000\n")
        .unwrap();
    wait_until("wheels driven", || {
        all_wheels(&running.world, driven_forward)
    });
    drop(client);
    wait_until("back to idle and braked", || {
        running.recorder.states().last() == Some(&RoverState::Idle)
            && all_wheels(&running.world, |w| w == WheelOutput::Braked)
    });
    // Stopped by the lost link, not by a timeout.
    assert!(running.recorder.safety_trips().is_empty());
    running.runtime.shutdown().unwrap();
}

#[test]
fn telemetry_and_video_reach_the_client() {
    let running = start();
    let client = connect(running.runtime.command_addr().unwrap());
    let mut writer = client.try_clone().unwrap();
    writer.write_all(b"CMD_POWER\n").unwrap();
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).unwrap();
    // Simulated battery: 7.4 V.
    assert_eq!(line, "CMD_POWER#7.40\n");

    let mut video = connect(running.runtime.video_addr().unwrap());
    let mut header = [0_u8; 4];
    video.read_exact(&mut header).unwrap();
    let mut frame = vec![0_u8; u32::from_le_bytes(header) as usize];
    video.read_exact(&mut frame).unwrap();
    assert_eq!(frame, [0xFF, 0xD8, 0xFF, 0xD9]);
    running.runtime.shutdown().unwrap();
}

/// Drive train that blocks the control thread once, when armed.
struct StallingDrivetrain {
    inner: Box<dyn Drivetrain>,
    armed: Arc<AtomicBool>,
}

impl Drivetrain for StallingDrivetrain {
    fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            // Far beyond the 250 ms loop watchdog.
            std::thread::sleep(Duration::from_millis(800));
        }
        self.inner.set_wheels(speeds)
    }

    fn brake(&mut self) -> Result<(), PortError> {
        self.inner.brake()
    }

    fn coast(&mut self) -> Result<(), PortError> {
        self.inner.coast()
    }
}

/// Placeholder while the real drive train is being wrapped.
struct NullDrivetrain;

impl Drivetrain for NullDrivetrain {
    fn set_wheels(&mut self, _speeds: WheelSpeeds) -> Result<(), PortError> {
        Ok(())
    }

    fn brake(&mut self) -> Result<(), PortError> {
        Ok(())
    }

    fn coast(&mut self) -> Result<(), PortError> {
        Ok(())
    }
}

#[test]
fn stalled_control_loop_trips_the_watchdog_until_resume() {
    let armed = Arc::new(AtomicBool::new(false));
    let stall = Arc::clone(&armed);
    let running = start_with(move |inner| {
        Box::new(StallingDrivetrain {
            inner,
            armed: stall,
        })
    });
    let commands = running.runtime.commands();
    let trip_flag = running.runtime.trip_flag();
    commands
        .send(
            Command::Drive(DriveCommand::Arcade {
                throttle: Speed::from_ratio_saturating(0.5),
                turn: Speed::ZERO,
            })
            .into(),
        )
        .unwrap();
    wait_until("wheels driven", || {
        all_wheels(&running.world, driven_forward)
    });

    armed.store(true, Ordering::SeqCst);
    // The supervisor raises the flag *before* cutting (ADR 0011): wait for
    // the cut-off itself, not only for the flag, or the test would race it.
    wait_until("watchdog trip and cut-off", || {
        trip_flag.is_raised()
            && running.world.emergency_stop().cut_count() >= 1
            && all_wheels(&running.world, |w| w == WheelOutput::Coasting)
    });
    wait_until("Halted(LoopStalled)", || {
        running.recorder.states().last() == Some(&RoverState::Halted(HaltReason::LoopStalled))
    });
    // Still cut while the flag is raised.
    assert!(trip_flag.is_raised());

    // Correlated `Resume`, as the TRP adapter will send it (ADR 0016): the
    // trip flag must still be lowered, and the outcome reported.
    let resume = RequestIds::new().next();
    commands
        .send(Request::correlated(resume, Command::Resume))
        .unwrap();
    wait_until("flag lowered and rover idle", || {
        !trip_flag.is_raised() && running.recorder.states().last() == Some(&RoverState::Idle)
    });
    wait_until("Resume outcome reported", || {
        running.recorder.count(|event| {
            *event
                == RoverEvent::CommandOutcome {
                    id: resume,
                    result: Ok(()),
                }
        }) == 1
    });
    // Writes are accepted again: the idle rover brakes its wheels.
    wait_until("wheels braked", || {
        all_wheels(&running.world, |w| w == WheelOutput::Braked)
    });
    running.runtime.shutdown().unwrap();
}

#[test]
fn failed_initialisation_cuts_the_outputs() {
    let composition = compose().unwrap();
    composition.world.drivetrain().faults().fail_always();
    let error = Runtime::start(composition.parts, &config()).unwrap_err();
    assert!(format!("{error:#}").contains("rover initialisation failed"));
    assert_eq!(composition.world.emergency_stop().cut_count(), 1);
}
