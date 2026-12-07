//! Scenario: an operator drives the rover by hand.

mod common;

use std::time::Duration;

use common::{Harness, arcade, speed};
use terrarover_core::command::{Command, CommandRejected, DriveCommand, HeadPose, ModeKind};
use terrarover_core::ports::WheelSpeeds;
use terrarover_core::state::RoverState;
use terrarover_core::units::Angle;
use terrarover_sim::{ServoOutput, SimWorld, WheelOutput};

#[test]
fn driving_forward_moves_the_rover_straight() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_secs(2), &arcade(0.5, 0.0), 2);

    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
    assert_eq!(h.world.board().wheels, [WheelOutput::Driven(speed(0.5)); 4]);
    let pose = h.world.pose();
    // 0.5 × 0.5 m/s for ~2 s, minus the 0.25 s acceleration ramp.
    assert!(pose.position.x > 0.4, "x = {}", pose.position.x);
    assert!(pose.position.y.abs() < 1e-3);
    assert!(pose.heading.abs() < 1e-3);
}

#[test]
fn acceleration_is_ramped() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(arcade(0.5, 0.0)).unwrap();
    h.tick();
    // 50 ms on a 500 ms full-scale ramp: 0.1 on the first cycle.
    assert_eq!(
        h.rover.applied_wheels(),
        WheelSpeeds::sides(speed(0.1), speed(0.1))
    );
    h.tick();
    assert_eq!(
        h.rover.applied_wheels(),
        WheelSpeeds::sides(speed(0.2), speed(0.2))
    );
}

#[test]
fn full_power_is_capped_by_the_governor() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_secs(1), &arcade(1.0, 0.0), 2);
    assert_eq!(h.world.board().wheels, [WheelOutput::Driven(speed(0.8)); 4]);
}

#[test]
fn turning_left_increases_heading() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_millis(500), &arcade(0.0, 0.4), 2);
    assert!(h.world.pose().heading > 0.3);
    assert!(h.world.pose().position.x.abs() < 1e-3, "spin in place");
}

#[test]
fn per_wheel_commands_are_applied() {
    let mut h = Harness::new(SimWorld::builder());
    let wheels = WheelSpeeds::sides(speed(0.3), speed(-0.3));
    h.run_sending(
        Duration::from_secs(1),
        &Command::Drive(DriveCommand::Wheels(wheels)),
        2,
    );
    assert_eq!(h.rover.applied_wheels(), wheels);
}

#[test]
fn stop_brakes_immediately() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_secs(1), &arcade(0.6, 0.0), 2);
    h.command(Command::Stop).unwrap();
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    let parked = h.world.pose();
    h.run(Duration::from_secs(1));
    assert_eq!(h.world.pose(), parked);
}

#[test]
fn drive_takes_over_an_autonomous_mode() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h.tick();
    h.command(arcade(0.3, 0.0)).unwrap();
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
}

#[test]
fn operator_points_the_head_within_limits() {
    let mut h = Harness::new(SimWorld::builder());
    let pose = HeadPose {
        pan: Angle::from_degrees(30.0).unwrap(),
        tilt: Angle::from_degrees(95.0).unwrap(),
    };
    h.command(Command::PointHead(pose)).unwrap();
    h.tick();
    assert_eq!(
        h.world.board().pan,
        ServoOutput::Holding(Angle::from_degrees(30.0).unwrap())
    );
    // Tilt clamped to the software limit (70°).
    assert_eq!(
        h.world.board().tilt,
        ServoOutput::Holding(Angle::from_degrees(70.0).unwrap())
    );
}

#[test]
fn driving_is_refused_while_halted() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::EmergencyStop).unwrap();
    h.tick();
    assert_eq!(
        h.command(arcade(0.5, 0.0)),
        Err(CommandRejected::NotAllowedInState)
    );
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    h.command(Command::Resume).unwrap();
    h.command(arcade(0.5, 0.0)).unwrap();
}
