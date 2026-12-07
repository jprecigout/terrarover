//! Simulated adapters for TerraRover, to run and test the core on a PC.
//!
//! Every port of `terrarover_core::ports` has a simulated equivalent here
//! (Adapter pattern), wired to a 2D world ([`world::SimWorld`], built with
//! [`world::SimWorldBuilder`]) so that motor orders move the rover and sensors
//! read obstacles, a line and a light source. Time comes from a
//! [`clock::ManualClock`] advanced by the test, which makes every scenario
//! deterministic. Faults are injected per adapter with [`fault::FaultInjector`].
//!
//! Typical use:
//!
//! ```
//! use std::time::Duration;
//! use terrarover_core::{Command, DriveCommand, Rover, RoverConfig};
//! use terrarover_core::units::Speed;
//! use terrarover_sim::SimWorld;
//!
//! let world = SimWorld::builder().build();
//! let mut rover = Rover::new(world.rover_ports(), RoverConfig::default())?;
//! rover.handle_command(Command::Drive(DriveCommand::Arcade {
//!     throttle: Speed::from_ratio_saturating(0.5),
//!     turn: Speed::ZERO,
//! }))?;
//! for _ in 0..10 {
//!     rover.tick();
//!     world.advance(Duration::from_millis(50));
//! }
//! assert!(world.pose().position.x > 0.0);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod actuators;
pub mod camera;
pub mod clock;
pub mod fault;
pub mod observer;
pub mod sensors;
pub mod world;

pub use actuators::{
    BoardSnapshot, DrivetrainCall, ServoCall, ServoOutput, SimBuzzer, SimDrivetrain,
    SimEmergencyStop, SimLedStrip, SimServo, WheelOutput,
};
pub use camera::SimCamera;
pub use clock::ManualClock;
pub use fault::{FaultInjector, InjectedFault};
pub use observer::EventRecorder;
pub use sensors::{SimBatteryMonitor, SimDistanceSensor, SimLightSensor, SimLineSensor};
pub use world::{Point, Pose, SimParams, SimWorld, SimWorldBuilder};
