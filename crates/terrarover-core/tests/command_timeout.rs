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

    // Default 5 s timeout (cycles every 50 ms from t = 0): still driving on
    // the cycle at exactly 5 s, i.e. after 101 cycles…
    assert_eq!(
        RoverConfig::default().safety.command_timeout,
        Duration::from_secs(5)
    );
    h.run(Duration::from_millis(5_050));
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
    // Twice the command timeout: without the refreshes the rover would have
    // stopped half-way, so the test only passes if they are taken into account.
    let duration = RoverConfig::default().safety.command_timeout * 2;
    h.run_sending(duration, &arcade(0.5, 0.0), 2);
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::Manual));
    assert!(h.events.safety_trips().is_empty());
}

#[test]
fn autonomous_modes_are_not_subject_to_the_command_timeout() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::LightFollowing))
        .unwrap();
    // Beyond the command timeout without any operator message: a manual
    // rover would have stopped by now.
    h.run(RoverConfig::default().safety.command_timeout * 2);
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
