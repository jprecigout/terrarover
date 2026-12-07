//! Scenario: the operator stops sending commands or loses the link
//! (safe-stop layers 1 and 2, `docs/architecture.md` § 9).

mod common;

use std::time::Duration;

use common::{Harness, arcade};
use terrarover_core::command::{Command, ModeKind};
use terrarover_core::config::RoverConfig;
use terrarover_core::event::SafetyTrip;
use terrarover_core::state::RoverState;
use terrarover_sim::{SimWorld, WheelOutput};

#[test]
fn silent_operator_stops_the_rover_after_the_command_timeout() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(arcade(0.5, 0.0)).unwrap();

    // 500 ms timeout: still driving on the cycle at exactly 500 ms…
    h.run(Duration::from_millis(550));
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
    // …stopped on the next one.
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.events.safety_trips(), [SafetyTrip::CommandTimeout]);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);

    let parked = h.world.pose();
    h.run(Duration::from_secs(1));
    assert_eq!(h.world.pose(), parked, "the rover no longer moves");
}

#[test]
fn commands_at_10_hz_keep_the_rover_driving() {
    let mut h = Harness::new(SimWorld::builder());
    h.run_sending(Duration::from_secs(5), &arcade(0.5, 0.0), 2);
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
    assert!(h.events.safety_trips().is_empty());
}

#[test]
fn autonomous_modes_are_not_subject_to_the_command_timeout() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::LightFollowing))
        .unwrap();
    h.run(Duration::from_secs(3));
    assert_eq!(
        h.rover.state(),
        RoverState::Active(ModeKind::LightFollowing)
    );
}

#[test]
fn link_lost_stops_any_mode() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h.tick();
    h.command(Command::LinkLost).unwrap();
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
}

#[test]
fn link_timeout_applies_when_heartbeats_are_required() {
    let mut config = RoverConfig::default();
    config.safety.require_heartbeat = true;
    let mut h = Harness::with_config(SimWorld::builder(), config);
    h.command(Command::SetMode(ModeKind::LightFollowing))
        .unwrap();
    h.run_sending(Duration::from_secs(3), &Command::Heartbeat, 10);
    assert_eq!(
        h.rover.state(),
        RoverState::Active(ModeKind::LightFollowing)
    );

    h.run(Duration::from_millis(2100));
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.events.safety_trips(), [SafetyTrip::LinkTimeout]);
}
