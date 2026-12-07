//! Shared harness of the integration scenarios: a [`Rover`] wired to a
//! [`SimWorld`], an [`EventRecorder`] and a fixed 50 ms cycle.

#![allow(dead_code)] // Each test binary uses a different subset of helpers.

use std::time::Duration;

use terrarover_core::command::{Command, CommandRejected, DriveCommand};
use terrarover_core::config::RoverConfig;
use terrarover_core::event::IndicatorObserver;
use terrarover_core::rover::{Rover, RoverStatus};
use terrarover_core::units::Speed;
use terrarover_sim::{EventRecorder, SimWorld, SimWorldBuilder};

/// Nominal control period, as in the default configuration.
pub const PERIOD: Duration = Duration::from_millis(50);

/// Rover + simulated world + event recorder.
pub struct Harness {
    pub world: SimWorld,
    pub rover: Rover,
    pub events: EventRecorder,
}

impl Harness {
    /// Builds the world and a rover with the default configuration.
    pub fn new(builder: SimWorldBuilder) -> Self {
        Self::with_config(builder, RoverConfig::default())
    }

    /// Builds the world and a rover with `config`.
    pub fn with_config(builder: SimWorldBuilder, config: RoverConfig) -> Self {
        let world = builder.build();
        let mut rover = Rover::new(world.rover_ports(), config).expect("valid simulated rover");
        let events = EventRecorder::new();
        rover.subscribe(Box::new(events.clone()));
        Self {
            world,
            rover,
            events,
        }
    }

    /// Also subscribes an indicator observer owning the simulated buzzer and LEDs.
    pub fn with_indicators(mut self) -> Self {
        let observer = IndicatorObserver::new(self.world.indicator_ports());
        self.rover.subscribe(Box::new(observer));
        self
    }

    /// Sends a command.
    pub fn command(&mut self, command: Command) -> Result<(), CommandRejected> {
        self.rover.handle_command(command)
    }

    /// One control cycle, then the clock moves to the next cycle.
    pub fn tick(&mut self) -> RoverStatus {
        let status = self.rover.tick();
        self.world.advance(PERIOD);
        status
    }

    /// Runs control cycles for `duration`.
    pub fn run(&mut self, duration: Duration) {
        for _ in 0..cycles(duration) {
            self.tick();
        }
    }

    /// Runs control cycles for `duration`, sending `command` before each
    /// cycle whose index is a multiple of `every` (operator at 10 Hz: `every = 2`).
    pub fn run_sending(&mut self, duration: Duration, command: &Command, every: u32) {
        for i in 0..cycles(duration) {
            if i % every == 0 {
                self.command(command.clone()).expect("command accepted");
            }
            self.tick();
        }
    }
}

/// Number of control cycles in `duration`.
pub fn cycles(duration: Duration) -> u32 {
    (duration.as_millis() / PERIOD.as_millis()) as u32
}

/// Builds a speed from a ratio literal.
pub fn speed(ratio: f32) -> Speed {
    Speed::from_ratio_saturating(ratio)
}

/// Arcade drive command.
pub fn arcade(throttle: f32, turn: f32) -> Command {
    Command::Drive(DriveCommand::Arcade {
        throttle: speed(throttle),
        turn: speed(turn),
    })
}
