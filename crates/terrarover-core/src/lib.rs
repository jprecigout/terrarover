//! Hardware-agnostic core of TerraRover, a four-wheel-drive robot car.
//!
//! This crate holds the domain and application logic and performs no I/O:
//! the hardware is reached only through the traits of [`ports`]
//! (hexagonal architecture, ADR 0001). Adapters live in other crates
//! (`terrarover-hardware` on the Raspberry Pi, `terrarover-sim` on a PC).
//!
//! Main entry points:
//! - [`rover::Rover`], the facade driven by the runtime through
//!   [`Rover::handle_command`](rover::Rover::handle_command) and
//!   [`Rover::tick`](rover::Rover::tick);
//! - [`command::Command`], the only way in;
//! - [`event::RoverEvent`] and [`event::RoverObserver`], the way out;
//! - [`safety`], the loop-watchdog primitives shared with the runtime.
//!
//! The architecture is described in `docs/architecture.md` and the design
//! patterns in `docs/design-patterns.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod command;
pub mod config;
pub mod event;
pub mod head;
pub mod kinematics;
pub mod modes;
pub mod ports;
pub mod rover;
pub mod safety;
pub mod state;
pub mod units;

pub use command::{
    Command, CommandRejected, DriveCommand, HeadPose, ModeKind, Request, RequestId, RequestIds,
};
pub use config::RoverConfig;
pub use event::{RoverEvent, RoverObserver};
pub use rover::{Rover, RoverError, RoverPorts, RoverStatus};
pub use state::{HaltReason, RoverState};
