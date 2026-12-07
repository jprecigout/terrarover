//! Scenario: indicators, emergency stop and shutdown (safe-stop layers 5 and 6).

mod common;

use std::time::Duration;

use common::{Harness, arcade};
use terrarover_core::command::{Command, CommandRejected};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_core::units::{Angle, Rgb};
use terrarover_sim::{ServoOutput, SimWorld, WheelOutput};

#[test]
fn operator_indicator_requests_reach_the_observer() {
    let mut h = Harness::new(SimWorld::builder()).with_indicators();
    let green = Rgb::new(0, 255, 0);
    h.command(Command::SetLeds(green)).unwrap();
    h.command(Command::SetBuzzer(true)).unwrap();
    assert!(h.world.leds().current().iter().all(|&c| c == green));
    assert!(h.world.buzzer().is_active());
}

#[test]
fn emergency_stop_brakes_and_shows_red() {
    let mut h = Harness::new(SimWorld::builder()).with_indicators();
    h.run_sending(Duration::from_millis(500), &arcade(0.5, 0.0), 2);
    h.command(Command::EmergencyStop).unwrap();
    h.tick();
    assert_eq!(
        h.rover.state(),
        RoverState::Halted(HaltReason::EmergencyStop)
    );
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    assert_eq!(h.world.leds().current()[0], Rgb::RED);
}

#[test]
fn shutdown_brakes_releases_head_and_turns_indicators_off() {
    let mut h = Harness::new(SimWorld::builder()).with_indicators();
    h.command(Command::SetBuzzer(true)).unwrap();
    h.run_sending(Duration::from_millis(500), &arcade(0.5, 0.0), 2);

    h.command(Command::Shutdown).unwrap();
    assert!(
        !h.world.buzzer().is_active(),
        "observer reacts to ShuttingDown"
    );
    let status = h.tick();
    assert!(status.finished);
    let board = h.world.board();
    assert_eq!(board.wheels, [WheelOutput::Braked; 4]);
    assert_eq!(board.pan, ServoOutput::Released);
    assert_eq!(board.tilt, ServoOutput::Released);
    assert_eq!(
        h.command(arcade(0.5, 0.0)),
        Err(CommandRejected::NotAllowedInState)
    );
    assert_eq!(
        h.command(Command::SetBuzzer(true)),
        Err(CommandRejected::NotAllowedInState)
    );
}

#[test]
fn dropping_the_rover_brakes_and_turns_indicators_off() {
    let h = Harness::new(SimWorld::builder()).with_indicators();
    let Harness {
        world, mut rover, ..
    } = h;
    rover.handle_command(Command::SetLeds(Rgb::RED)).unwrap();
    rover
        .handle_command(Command::Drive(terrarover_core::DriveCommand::Arcade {
            throttle: common::speed(0.5),
            turn: common::speed(0.0),
        }))
        .unwrap();
    for _ in 0..5 {
        rover.tick();
        world.advance(common::PERIOD);
    }
    assert!(matches!(world.board().wheels[0], WheelOutput::Driven(_)));

    drop(rover);
    let board = world.board();
    assert_eq!(board.wheels, [WheelOutput::Braked; 4]);
    assert_eq!(board.pan, ServoOutput::Released);
    assert_eq!(world.leds().current()[0], Rgb::OFF);
}

#[test]
fn the_head_is_centered_at_start_up() {
    let h = Harness::new(SimWorld::builder());
    assert_eq!(h.world.board().pan, ServoOutput::Holding(Angle::CENTER));
    assert_eq!(h.world.board().tilt, ServoOutput::Holding(Angle::CENTER));
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
}
