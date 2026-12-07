//! Scenario: obstacle avoidance with the scanning range finder.

mod common;

use std::time::Duration;

use common::Harness;
use terrarover_core::command::{Command, CommandRejected, HeadPose, ModeKind};
use terrarover_core::state::RoverState;
use terrarover_core::units::Angle;
use terrarover_sim::{Point, ServoCall, SimWorld};

#[test]
fn cruises_forward_in_open_space() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();
    h.run(Duration::from_secs(4));
    assert!(
        h.world.pose().position.x > 0.1,
        "x = {}",
        h.world.pose().position.x
    );
    assert_eq!(h.world.collisions(), 0);
}

#[test]
fn turns_away_from_a_wall_at_25_cm_without_hitting_it() {
    // Wall across the path, 25 cm in front of the rover center.
    let mut h =
        Harness::new(SimWorld::builder().wall(Point::new(0.25, -2.0), Point::new(0.25, 2.0)));
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();

    let mut max_heading = 0.0_f32;
    for _ in 0..common::cycles(Duration::from_secs(4)) {
        h.tick();
        max_heading = max_heading.max(h.world.pose().heading.abs());
        assert!(
            h.world.pose().position.x < 0.15 + 1e-3,
            "never closer than the body radius"
        );
    }

    assert_eq!(h.world.collisions(), 0);
    assert!(
        max_heading > 0.5,
        "the rover turned (max |heading| = {max_heading})"
    );
    assert_eq!(
        h.rover.state(),
        RoverState::Active(ModeKind::ObstacleAvoidance)
    );
}

#[test]
fn the_head_scans_left_and_right() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();
    h.run(Duration::from_secs(2));
    let angles: Vec<f32> = h
        .world
        .pan()
        .calls()
        .iter()
        .filter_map(|c| match c {
            ServoCall::SetAngle(a) => Some(a.degrees()),
            ServoCall::Release => None,
        })
        .collect();
    assert!(angles.contains(&60.0));
    assert!(angles.contains(&-60.0));
}

#[test]
fn the_mode_owns_the_head_until_it_ends() {
    let mut h = Harness::new(SimWorld::builder());
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();
    h.run(Duration::from_millis(500));
    let pose = HeadPose {
        pan: Angle::from_degrees(20.0).unwrap(),
        tilt: Angle::CENTER,
    };
    assert_eq!(
        h.command(Command::PointHead(pose)),
        Err(CommandRejected::HeadBusy)
    );

    // Leaving the mode hands the head back, re-centered.
    h.command(Command::Stop).unwrap();
    h.tick();
    assert_eq!(h.rover.head_target(), HeadPose::CENTER);
    h.command(Command::PointHead(pose)).unwrap();
}

#[test]
fn never_advances_towards_a_close_obstacle() {
    // Wall 12 cm ahead (the simulated body radius is 10 cm): the rover may
    // turn in place or move sideways after turning, never towards the wall.
    let mut h =
        Harness::new(SimWorld::builder().wall(Point::new(0.12, -2.0), Point::new(0.12, 2.0)));
    h.command(Command::SetMode(ModeKind::ObstacleAvoidance))
        .unwrap();
    h.run(Duration::from_secs(1));
    assert!(h.world.pose().position.x <= 1e-3);
    assert_eq!(h.world.collisions(), 0);
}
