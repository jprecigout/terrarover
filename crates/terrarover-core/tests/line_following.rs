//! Scenario: line following with the three IR sensors.

mod common;

use std::time::Duration;

use common::Harness;
use terrarover_core::command::{Command, ModeKind};
use terrarover_core::state::RoverState;
use terrarover_sim::{Point, SimParams, SimWorld, WheelOutput};

fn active_line_following(builder: terrarover_sim::SimWorldBuilder) -> Harness {
    let mut h = Harness::new(builder);
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h
}

#[test]
fn follows_a_straight_line() {
    let mut h = active_line_following(
        SimWorld::builder().line(&[Point::new(-1.0, 0.0), Point::new(5.0, 0.0)]),
    );
    h.run(Duration::from_secs(3));
    let pose = h.world.pose();
    // 0.2 × 0.5 m/s ≈ 0.1 m/s.
    assert!(pose.position.x > 0.2, "x = {}", pose.position.x);
    assert!(pose.position.y.abs() < 0.01);
}

#[test]
fn follows_a_bend() {
    // Straight, then a 45° bend to the left after 20 cm.
    let mut h = active_line_following(SimWorld::builder().line(&[
        Point::new(-1.0, 0.0),
        Point::new(0.2, 0.0),
        Point::new(1.2, 1.0),
    ]));
    h.run(Duration::from_secs(8));
    let pose = h.world.pose();
    assert!(pose.position.y > 0.2, "went up the bend: {pose:?}");
    // Stayed close to the bent part: distance to the line y = x − 0.2.
    let off = (pose.position.y - pose.position.x + 0.2).abs() / 2f32.sqrt();
    assert!(off < 0.12, "off the line by {off} m: {pose:?}");
}

#[test]
fn turns_towards_a_line_seen_on_the_left() {
    // The line passes under the left sensor only (sensors 2 cm apart).
    let mut h = active_line_following(
        SimWorld::builder().line(&[Point::new(-1.0, 0.02), Point::new(5.0, 0.02)]),
    );
    h.tick();
    let wheels = h.rover.applied_wheels();
    assert!(wheels.front_left < wheels.front_right);
}

#[test]
fn sharp_turn_keeps_its_curvature_under_the_speed_cap() {
    // No ramp, to observe the governor cap alone.
    let mut config = terrarover_core::config::RoverConfig::default();
    config.safety.full_scale_ramp = Duration::ZERO;
    let line = config.modes.line;
    // The line passes under the left sensor only: sharp left turn
    // (−0.49 / 0.98), above the 0.8 cap.
    let mut h = Harness::with_config(
        SimWorld::builder().line(&[Point::new(-1.0, 0.02), Point::new(5.0, 0.02)]),
        config,
    );
    h.command(Command::SetMode(ModeKind::LineFollowing))
        .unwrap();
    h.tick();
    let wheels = h.rover.applied_wheels();
    assert!((wheels.front_right.ratio() - 0.8).abs() < 1e-6);
    let requested = line.sharp_inner.ratio() / line.sharp_outer.ratio();
    let applied = wheels.front_left.ratio() / wheels.front_right.ratio();
    assert!(
        (applied - requested).abs() < 1e-5,
        "{applied} vs {requested}"
    );
}

#[test]
fn stops_on_a_wide_mark() {
    // A 6 cm wide line is seen by all three sensors: stop mark.
    let params = SimParams {
        line_width: 0.06,
        ..SimParams::default()
    };
    let mut h = active_line_following(
        SimWorld::builder()
            .params(params)
            .line(&[Point::new(-1.0, 0.0), Point::new(5.0, 0.0)]),
    );
    h.run(Duration::from_secs(1));
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    assert!(h.world.pose().position.x.abs() < 1e-6);
}

#[test]
fn stops_after_losing_the_line() {
    // The line ends 10 cm ahead of the sensors.
    let mut h = active_line_following(
        SimWorld::builder().line(&[Point::new(-1.0, 0.0), Point::new(0.2, 0.0)]),
    );
    h.run(Duration::from_secs(4));
    assert_eq!(h.rover.state(), RoverState::Active(ModeKind::LineFollowing));
    assert_eq!(h.world.board().wheels, [WheelOutput::Braked; 4]);
    let stopped = h.world.pose();
    // Sensors 10 cm ahead of the center: lost at x ≈ 0.11, then ≤ 0.55 s at ~0.1 m/s.
    assert!(stopped.position.x < 0.2, "x = {}", stopped.position.x);
    h.run(Duration::from_secs(1));
    assert_eq!(h.world.pose(), stopped);
}
