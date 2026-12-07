//! Simulated composition (`run --sim`): the whole program on a PC.
//!
//! The adapters of `terrarover-sim` replace the hardware: a 2D room with
//! walls, a line on the floor and a light source ([`SimWorld`]), a simulated
//! camera and PWM board. The world normally runs on a
//! [`ManualClock`] advanced by the tests; here a [`ClockPump`] thread makes
//! it follow real time, so that the runtime, the network servers and the
//! Freenove client behave as on the rover.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context;
use terrarover_core::ports::{CameraSettings, Clock};
use terrarover_core::safety::TripFlag;
use terrarover_core::units::Timestamp;
use terrarover_sim::{ManualClock, Point, Pose, SimWorld};

use crate::runtime::RuntimeParts;

/// Period of the clock pump: well below the 50 ms control period, so that
/// simulated time never lags real time by more than a few milliseconds.
const PUMP_PERIOD: Duration = Duration::from_millis(2);

/// Simulated world plus everything needed to run it with the runtime.
#[derive(Debug)]
pub struct SimComposition {
    /// Handles of the simulated adapters (inspection, fault injection).
    pub world: SimWorld,
    /// Parts for [`Runtime::start`](crate::runtime::Runtime::start).
    pub parts: RuntimeParts,
    /// Keeps the world clock in step with real time; stop it after the runtime.
    pub clock_pump: ClockPump,
}

/// Builds the demonstration world: a 4 m × 4 m room centered on the rover,
/// a 2 m line ahead of it and a light source in a corner.
///
/// # Errors
/// The clock pump thread cannot be started.
pub fn compose() -> anyhow::Result<SimComposition> {
    let trip_flag = Arc::new(TripFlag::new());
    let corners = [
        Point::new(-2.0, -2.0),
        Point::new(2.0, -2.0),
        Point::new(2.0, 2.0),
        Point::new(-2.0, 2.0),
    ];
    let mut builder = SimWorld::builder()
        .pose(Pose::new(0.0, 0.0, 0.0))
        .line(&[
            Point::new(0.0, 0.0),
            Point::new(1.0, 0.0),
            Point::new(1.5, 0.5),
        ])
        .light_source(Point::new(1.8, 1.8))
        .trip_flag(Arc::clone(&trip_flag));
    for (i, &corner) in corners.iter().enumerate() {
        builder = builder.wall(corner, corners[(i + 1) % corners.len()]);
    }
    let world = builder.build();
    let clock_pump = ClockPump::start(world.clock())?;
    let parts = RuntimeParts {
        rover: world.rover_ports(),
        indicators: world.indicator_ports(),
        camera: Some(world.camera()),
        capture: CameraSettings::default(),
        trip_flag,
        observers: Vec::new(),
    };
    Ok(SimComposition {
        world,
        parts,
        clock_pump,
    })
}

/// Thread advancing a [`ManualClock`] in step with the system monotonic clock.
///
/// RAII pattern: dropping the pump stops and joins its thread.
#[derive(Debug)]
pub struct ClockPump {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ClockPump {
    /// Starts pumping `clock` from its current time.
    ///
    /// # Errors
    /// The thread cannot be created.
    pub fn start(clock: Arc<ManualClock>) -> anyhow::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let origin = clock.now();
        let started = Instant::now();
        let thread = std::thread::Builder::new()
            .name("sim-clock".to_owned())
            .spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    // Only ever moves forward: `origin + elapsed` grows.
                    clock.set(Timestamp::from_elapsed(
                        origin.elapsed() + started.elapsed(),
                    ));
                    std::thread::sleep(PUMP_PERIOD);
                }
            })
            .context("cannot start the simulated clock thread")?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for ClockPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::error!("simulated clock thread panicked");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pump_follows_real_time() {
        let clock = Arc::new(ManualClock::new());
        let pump = ClockPump::start(Arc::clone(&clock)).unwrap();
        let started = Instant::now();
        while clock.now().elapsed() < Duration::from_millis(20) {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "clock not pumped"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(pump);
        let stopped_at = clock.now();
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(clock.now(), stopped_at);
    }

    #[test]
    fn composition_provides_every_part() {
        let composition = compose().unwrap();
        assert!(composition.parts.camera.is_some());
        assert!(Arc::ptr_eq(
            &composition.parts.trip_flag,
            &composition.world.trip_flag()
        ));
    }
}
