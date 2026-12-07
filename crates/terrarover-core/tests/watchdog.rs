//! Scenario: the loop watchdog trips (safe-stop layer 4, ADR 0011).
//!
//! The runtime supervisor does not exist yet; the test plays its role with
//! the core primitives: [`Heartbeat`], [`LoopWatchdog`], [`TripFlag`] and the
//! emergency cut-off, then forwards `Command::WatchdogTripped`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Harness, PERIOD, arcade};
use terrarover_core::command::{Command, CommandRejected, ModeKind};
use terrarover_core::event::SafetyTrip;
use terrarover_core::ports::{Clock, EmergencyStop};
use terrarover_core::safety::{Heartbeat, LoopWatchdog, TripFlag};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_sim::{SimWorld, WheelOutput};

/// Supervisor stand-in: one supervision period.
///
/// Returns `true` when it has just tripped (the caller then sends
/// `WatchdogTripped`, as the real supervisor does on the command channel).
fn supervise(h: &Harness, heartbeat: &Heartbeat, watchdog: LoopWatchdog, flag: &TripFlag) -> bool {
    let now = h.world.clock().now();
    if flag.is_raised() {
        // Repeated cut-off while the flag is raised.
        h.world.emergency_stop().cut_all().unwrap();
        return false;
    }
    if watchdog.check(now, heartbeat) {
        flag.raise();
        h.world.emergency_stop().cut_all().unwrap();
        return true;
    }
    false
}

fn harness_with_flag() -> (Harness, Arc<TripFlag>) {
    let flag = Arc::new(TripFlag::new());
    let h = Harness::new(SimWorld::builder().trip_flag(Arc::clone(&flag)));
    (h, flag)
}

#[test]
fn stalled_loop_is_cut_then_halted_then_resumed() {
    let (mut h, flag) = harness_with_flag();
    let heartbeat = Heartbeat::new();
    let watchdog = LoopWatchdog::new(Duration::from_millis(250));

    // Normal driving: one beat per cycle, the supervisor stays quiet.
    for i in 0..20 {
        if i % 2 == 0 {
            h.command(arcade(0.5, 0.0)).unwrap();
        }
        h.tick();
        heartbeat.beat(h.world.clock().now());
        assert!(!supervise(&h, &heartbeat, watchdog, &flag));
    }
    assert_eq!(
        h.world.board().wheels,
        [WheelOutput::Driven(common::speed(0.5)); 4]
    );

    // The control loop stalls for 300 ms: no tick, no beat.
    let mut tripped = false;
    for _ in 0..6 {
        h.world.advance(PERIOD);
        tripped |= supervise(&h, &heartbeat, watchdog, &flag);
    }
    assert!(tripped && flag.is_raised());
    assert_eq!(
        h.world.board().wheels,
        [WheelOutput::Coasting; 4],
        "motors cut"
    );

    // The loop resumes and processes the supervisor's command first.
    let calls_before = h.world.drivetrain().call_count();
    h.command(Command::WatchdogTripped).unwrap();
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::LoopStalled));
    assert!(h.events.safety_trips().contains(&SafetyTrip::LoopStalled));

    // While halted: no actuator write at all, so no spurious `Fault`.
    for _ in 0..10 {
        h.tick();
        heartbeat.beat(h.world.clock().now());
        supervise(&h, &heartbeat, watchdog, &flag);
    }
    assert_eq!(h.world.drivetrain().call_count(), calls_before);
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::LoopStalled));
    assert_eq!(
        h.command(arcade(0.5, 0.0)),
        Err(CommandRejected::NotAllowedInState)
    );

    // Operator resumes; the runtime lowers the flag before the next tick.
    h.command(Command::Resume).unwrap();
    assert_eq!(h.rover.state(), RoverState::Idle);
    flag.clear();
    h.tick();
    assert_eq!(
        h.world.board().wheels,
        [WheelOutput::Braked; 4],
        "brake re-applied"
    );

    // Driving works again.
    h.run_sending(Duration::from_secs(1), &arcade(0.5, 0.0), 2);
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
    assert_eq!(
        h.world.board().wheels,
        [WheelOutput::Driven(common::speed(0.5)); 4]
    );
}

#[test]
fn cycle_caught_by_the_cut_off_ends_in_loop_stalled_not_fault() {
    let (mut h, flag) = harness_with_flag();
    h.run_sending(Duration::from_millis(500), &arcade(0.5, 0.0), 2);

    // The supervisor trips while a cycle is about to write.
    flag.raise();
    h.world.emergency_stop().cut_all().unwrap();
    h.command(arcade(0.5, 0.0)).unwrap();
    h.tick();
    // The refused write turned into a fault…
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::Fault));
    // …which `WatchdogTripped` overrides, otherwise the rover would be stuck
    // (the test brake of a Resume from Fault is refused while the flag is up).
    assert_eq!(
        h.command(Command::Resume),
        Err(CommandRejected::HaltCauseActive)
    );
    h.command(Command::WatchdogTripped).unwrap();
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::LoopStalled));

    h.command(Command::Resume).unwrap();
    flag.clear();
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
}

#[test]
fn dropping_the_rover_while_loop_stalled_falls_back_to_cut_all() {
    let (mut h, flag) = harness_with_flag();
    h.run_sending(Duration::from_millis(500), &arcade(0.5, 0.0), 2);
    flag.raise();
    h.world.emergency_stop().cut_all().unwrap();
    h.command(Command::WatchdogTripped).unwrap();
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::LoopStalled));
    let cuts_before = h.world.emergency_stop().cut_count();
    let calls_before = h.world.drivetrain().call_count();

    // Flag still raised: the RAII brake is refused, so the rover cuts everything.
    let Harness { world, rover, .. } = h;
    drop(rover);
    let calls = world.drivetrain().calls();
    assert_eq!(calls.len(), calls_before + 1);
    assert_eq!(calls.last(), Some(&terrarover_sim::DrivetrainCall::Brake));
    assert_eq!(world.emergency_stop().cut_count(), cuts_before + 1);
    assert_eq!(world.board().wheels, [WheelOutput::Coasting; 4]);
}

#[test]
fn watchdog_tripped_is_ignored_while_shutting_down() {
    let (mut h, _flag) = harness_with_flag();
    h.command(Command::Shutdown).unwrap();
    h.command(Command::WatchdogTripped).unwrap();
    assert_eq!(h.rover.state(), RoverState::ShuttingDown);
    assert!(h.tick().finished);
}
