//! Scenario: battery supervision (safe-stop layer 3).

mod common;

use std::time::Duration;

use common::Harness;
use terrarover_core::command::{Command, CommandRejected, ModeKind};
use terrarover_core::event::{RoverEvent, SafetyTrip};
use terrarover_core::state::{HaltReason, RoverState};
use terrarover_core::units::{Rgb, Voltage};
use terrarover_sim::{SimWorld, WheelOutput};

fn mv(value: u32) -> Voltage {
    Voltage::from_millivolts(value)
}

fn battery_low_events(h: &Harness) -> usize {
    h.events.count(|e| matches!(e, RoverEvent::BatteryLow(_)))
}

#[test]
fn low_battery_is_reported_once_without_stopping() {
    let mut h = Harness::new(SimWorld::builder().battery(mv(6700)));
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h.run(Duration::from_secs(6));
    assert_eq!(battery_low_events(&h), 1);
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::LineFollowing));
}

#[test]
fn a_single_sag_is_filtered_out() {
    let mut h = Harness::new(SimWorld::builder().battery(mv(7400)));
    h.run(Duration::from_secs(3));
    // One reading under the critical threshold (motor inrush), then back.
    h.world.set_battery(mv(5000));
    h.run(Duration::from_secs(1));
    h.world.set_battery(mv(7400));
    h.run(Duration::from_secs(5));
    assert_eq!(battery_low_events(&h), 0);
    assert_eq!(h.rover.state(), RoverState::Idle);
}

#[test]
fn resume_is_refused_while_the_battery_is_critical_whatever_the_halt_reason() {
    let mut h = Harness::new(SimWorld::builder().battery(mv(7400)));
    h.run(Duration::from_secs(2));
    h.command(Command::EmergencyStop).unwrap();
    h.tick();

    // The battery collapses while halted for another reason: the halt reason
    // stays `EmergencyStop`, but resuming must still be refused.
    h.world.set_battery(mv(6000));
    h.run(Duration::from_secs(4));
    assert_eq!(
        h.rover.state(),
        RoverState::Halted(HaltReason::EmergencyStop)
    );
    assert_eq!(
        h.command(Command::Resume),
        Err(CommandRejected::HaltCauseActive)
    );

    h.world.set_battery(mv(7200));
    h.run(Duration::from_secs(4));
    h.command(Command::Resume).unwrap();
    assert_eq!(h.rover.state(), RoverState::Idle);
}

#[test]
fn critical_battery_halts_until_recovered() {
    let mut h = Harness::new(SimWorld::builder().battery(mv(7400))).with_indicators();
    h.command(Command::SetMode(ModeKind::LightFollowing))
        .unwrap();
    h.run(Duration::from_secs(2));

    h.world.set_battery(mv(6000));
    // Median of 5 needs 3 low samples (~3 s), then the 3 s grace period.
    h.run(Duration::from_secs(8));
    assert_eq!(
        h.rover.state(),
        RoverState::Halted(HaltReason::BatteryCritical)
    );
    assert!(
        h.events
            .safety_trips()
            .contains(&SafetyTrip::BatteryCritical)
    );
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    assert_eq!(
        h.world.leds().current()[0],
        Rgb::RED,
        "indicator shows the halt"
    );

    // Above critical but within the hysteresis: still refused.
    h.world.set_battery(mv(6500));
    h.run(Duration::from_secs(4));
    assert_eq!(
        h.command(Command::Resume),
        Err(CommandRejected::HaltCauseActive)
    );

    // Charged pack: accepted once the median has caught up.
    h.world.set_battery(mv(7200));
    h.run(Duration::from_secs(4));
    h.command(Command::Resume).unwrap();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.leds().current()[0], Rgb::OFF);
}
