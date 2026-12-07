//! Scenario: the drive-train register cache is invalidated when the trip
//! counter changes (`docs/architecture.md` § 9.1, "Cache des canaux").
//!
//! Without the invalidation, a brake identical to the one written before the
//! cut-off would be skipped by the cache and the wheels would stay
//! free-wheeling while the rover believes them braked.

mod common;

use std::sync::Arc;

use common::Harness;
use terrarover_core::command::Command;
use terrarover_core::ports::EmergencyStop;
use terrarover_core::safety::TripFlag;
use terrarover_core::state::RoverState;
use terrarover_sim::{SimWorld, WheelOutput};

#[test]
fn identical_brake_is_rewritten_after_a_trip() {
    let flag = Arc::new(TripFlag::new());
    let mut h = Harness::new(SimWorld::builder().trip_flag(Arc::clone(&flag)));
    h.command(Command::Stop).unwrap();
    h.tick();
    // Construction braked the wheels: the cache holds "braked".
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    let writes_before = h.world.drivetrain().channel_writes();

    // External cut-off by the supervisor.
    flag.raise();
    h.world.emergency_stop().cut_all().unwrap();
    assert_eq!(h.world.board().wheels, [WheelOutput::Coasting; 4]);
    h.command(Command::WatchdogTripped).unwrap();
    h.tick();
    h.command(Command::Resume).unwrap();
    flag.clear();

    // Same order as before the cut-off ("brake"), yet it must reach the board.
    h.tick();
    assert_eq!(h.rover.state(), RoverState::Idle);
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    assert_eq!(h.world.drivetrain().channel_writes(), writes_before + 4);
    assert_eq!(flag.trip_count(), 1);
}
