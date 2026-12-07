//! Scenario: hardware faults injected in the simulated ports.

mod common;

use std::time::Duration;

use common::{Harness, arcade};
use terrarover_core::command::{Command, CommandRejected, ModeKind};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_sim::{Point, SimWorld, WheelOutput};

#[test]
fn drive_train_failure_halts_and_cuts_everything() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_millis(500), &arcade(0.5, 0.0), 2);
    // The bus dies: set_wheels and brake both fail.
    h.world.drivetrain().faults().fail_always();
    h.command(arcade(0.5, 0.0)).unwrap();
    h.tick();

    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::Fault));
    assert_eq!(h.world.emergency_stop().cut_count(), 1);
    assert_eq!(h.world.board().wheels, [WheelOutput::Coasting; 4]);

    assert_eq!(
        h.command(Command::Resume),
        Err(CommandRejected::HaltCauseActive)
    );
    h.world.drivetrain().faults().heal();
    h.command(Command::Resume).unwrap();
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
}

#[test]
fn transient_sensor_errors_are_tolerated_but_repeated_ones_halt() {
    let mut h =
        Harness::new(SimWorld::builder().line(&[Point::new(-1.0, 0.0), Point::new(5.0, 0.0)]));
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h.run(Duration::from_millis(500));

    // Three consecutive failures are tolerated (`max_consecutive_sensor_errors`).
    let line = h.world.line_sensor().faults().clone();
    line.fail_always();
    h.run(Duration::from_millis(150));
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::LineFollowing));
    line.heal();
    h.run(Duration::from_millis(100));

    line.fail_always();
    h.run(Duration::from_millis(200));
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::Fault));
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
}

#[test]
fn battery_probe_failure_halts() {
    let mut h = Harness::new(SimWorld::builder());
    h.world.battery_monitor().faults().fail_always();
    // One read per second (t = 0, 1, 2 s): three failures are tolerated…
    h.run(Duration::from_millis(2050));
    assert_eq!(h.rover.state(), RoverState::Idle);
    // …the fourth one (t = 3 s) halts.
    h.run(Duration::from_secs(1));
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::Fault));
}

#[test]
fn head_failure_halts() {
    let mut h = Harness::new(SimWorld::builder());
    h.world.pan().faults().fail_always();
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();
    h.run(Duration::from_millis(500));
    assert_eq!(h.rover.state(), RoverState::Halted(HaltReason::Fault));
}
