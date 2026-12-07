//! [`DistanceSensor`] adapter for the HC-SR04 ultrasonic range finder.
//!
//! Measurement (ADR 0004, `docs/materiel.md` § 6):
//! 1. discard echo edges left over from a previous measurement;
//! 2. pulse the trigger line high for at least 10 µs;
//! 3. wait for the rising edge of the echo, then for the falling edge; the
//!    kernel timestamps both edges, so the pulse width does not depend on the
//!    scheduler;
//! 4. `distance = pulse width × speed of sound / 2` (round trip).
//!
//! The echo timeout is derived from the maximum range: 3 m → 6 m round trip →
//! about 17.5 ms at 343 m/s. Without an obstacle the module keeps echo high
//! for about 38 ms, so it is also not re-triggered before `min_interval`
//! (60 ms, datasheet recommendation): a call arriving earlier returns the
//! previous result without touching the lines.
//!
//! The GPIO access is behind the small [`EchoPins`] trait so that this logic
//! is tested on a PC with a scripted fake; the `gpiocdev` implementation is
//! `gpio::CdevEchoPins`.

use std::sync::Arc;
use std::time::Duration;

use terrarover_core::ports::{BoxedCause, Clock, DistanceSensor, PortError};
use terrarover_core::units::{Distance, Timestamp};

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "hc-sr04";

/// One edge of the echo line, timestamped by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EchoEdge {
    /// `true` for a low-to-high transition.
    pub rising: bool,
    /// Kernel timestamp (monotonic clock), only compared with other edges.
    pub timestamp: Duration,
}

/// Low-level access to the trigger and echo lines of an HC-SR04.
///
/// Port of the hardware crate (not of the core): it isolates `gpiocdev` from
/// the measurement logic of [`HcSr04`].
pub trait EchoPins: Send {
    /// Drops every echo edge already queued.
    ///
    /// # Errors
    /// Returns the GPIO error.
    fn discard_pending_edges(&mut self) -> Result<(), BoxedCause>;

    /// Drives the trigger line high for `pulse`, then low again.
    ///
    /// # Errors
    /// Returns the GPIO error.
    fn trigger(&mut self, pulse: Duration) -> Result<(), BoxedCause>;

    /// Waits at most `timeout` for the next echo edge; `Ok(None)` on timeout.
    ///
    /// # Errors
    /// Returns the GPIO error.
    fn wait_edge(&mut self, timeout: Duration) -> Result<Option<EchoEdge>, BoxedCause>;
}

/// Timing parameters of the HC-SR04.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct HcSr04Config {
    /// Largest reported distance; longer echoes give `Ok(None)`.
    pub max_range: Distance,
    /// Minimum time between two triggers (residual echoes).
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub min_interval: Duration,
    /// Trigger pulse length (≥ 10 µs).
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub trigger_pulse: Duration,
    /// Longest wait for the echo to start after the trigger.
    #[cfg_attr(
        feature = "serde",
        serde(with = "terrarover_core::config::duration_format")
    )]
    pub echo_start_timeout: Duration,
    /// Speed of sound, in millimetres per second (343 000 at 20 °C).
    pub speed_of_sound_mm_per_s: u32,
}

impl Default for HcSr04Config {
    /// Freenove range (3 m) and usual HC-SR04 datasheet timings, to be
    /// confirmed on the module (`docs/materiel.md` § 6).
    fn default() -> Self {
        Self {
            max_range: Distance::from_mm(3000),
            min_interval: Duration::from_millis(60),
            trigger_pulse: Duration::from_micros(10),
            // The module emits its 8-cycle 40 kHz burst (200 µs) before
            // raising echo; 5 ms leaves a wide margin (to be measured).
            echo_start_timeout: Duration::from_millis(5),
            speed_of_sound_mm_per_s: 343_000,
        }
    }
}

impl HcSr04Config {
    /// Longest echo pulse for an obstacle at `max_range`:
    /// `2 × range / speed of sound`.
    #[must_use]
    pub fn echo_timeout(&self) -> Duration {
        let speed = u64::from(self.speed_of_sound_mm_per_s.max(1));
        let round_trip_mm = 2 * u64::from(self.max_range.as_mm());
        // mm / (mm/s) = s; scaled to nanoseconds before dividing to keep
        // precision, and rounded up so that an echo exactly at max range fits.
        Duration::from_nanos((round_trip_mm * 1_000_000_000).div_ceil(speed))
    }

    /// Distance for an echo pulse of `width`: `width × speed / 2`.
    #[must_use]
    pub fn distance_for(&self, width: Duration) -> Distance {
        let nanos = u64::try_from(width.as_nanos()).unwrap_or(u64::MAX);
        // ns × mm/s / 1e9 = mm; halved for the round trip.
        let mm = u128::from(nanos) * u128::from(self.speed_of_sound_mm_per_s) / 2_000_000_000;
        Distance::from_mm(u32::try_from(mm).unwrap_or(u32::MAX))
    }
}

/// [`DistanceSensor`] for the HC-SR04.
///
/// Adapter pattern: echo pulse width → [`Distance`].
pub struct HcSr04<P: EchoPins> {
    pins: P,
    config: HcSr04Config,
    clock: Arc<dyn Clock>,
    last_trigger: Option<Timestamp>,
    last_result: Option<Distance>,
}

impl<P: EchoPins> std::fmt::Debug for HcSr04<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HcSr04")
            .field("config", &self.config)
            .field("last_result", &self.last_result)
            .finish_non_exhaustive()
    }
}

impl<P: EchoPins> HcSr04<P> {
    /// Creates the adapter. `clock` enforces `min_interval` between triggers.
    #[must_use]
    pub fn new(pins: P, config: HcSr04Config, clock: Arc<dyn Clock>) -> Self {
        Self {
            pins,
            config,
            clock,
            last_trigger: None,
            last_result: None,
        }
    }

    /// Waits for the next edge of the requested direction, skipping the
    /// others (a stray falling edge before the rising one, for instance).
    ///
    /// The deadline is computed once: each wait only gets the time left, so
    /// a noisy echo line producing endless unwanted edges cannot hold the
    /// control cycle longer than `timeout` (plus one edge read).
    fn wait_for(&mut self, rising: bool, timeout: Duration) -> Result<Option<EchoEdge>, PortError> {
        let deadline = self.clock.now().saturating_add(timeout);
        loop {
            let remaining = deadline.saturating_since(self.clock.now());
            if remaining.is_zero() {
                return Ok(None);
            }
            match self.pins.wait_edge(remaining).map_err(gpio_error)? {
                Some(edge) if edge.rising == rising => return Ok(Some(edge)),
                Some(_) => continue,
                None => return Ok(None),
            }
        }
    }

    fn measure_now(&mut self) -> Result<Option<Distance>, PortError> {
        self.pins.discard_pending_edges().map_err(gpio_error)?;
        self.pins
            .trigger(self.config.trigger_pulse)
            .map_err(gpio_error)?;
        let Some(start) = self.wait_for(true, self.config.echo_start_timeout)? else {
            // No echo at all: nothing in range, or module unplugged.
            return Ok(None);
        };
        let Some(end) = self.wait_for(false, self.config.echo_timeout())? else {
            // Echo still high after the range timeout: no obstacle in range.
            return Ok(None);
        };
        let distance = self
            .config
            .distance_for(end.timestamp.saturating_sub(start.timestamp));
        Ok((distance <= self.config.max_range).then_some(distance))
    }
}

/// Wraps a GPIO error into a [`PortError`].
fn gpio_error(cause: BoxedCause) -> PortError {
    PortError::Communication {
        device: DEVICE,
        cause,
    }
}

impl<P: EchoPins> DistanceSensor for HcSr04<P> {
    fn measure(&mut self) -> Result<Option<Distance>, PortError> {
        let now = self.clock.now();
        // No let-chain: the workspace MSRV (1.85) predates them.
        let too_soon = self
            .last_trigger
            .is_some_and(|last| now.saturating_since(last) < self.config.min_interval);
        if too_soon {
            return Ok(self.last_result);
        }
        self.last_trigger = Some(now);
        // Forget the previous result first: on error it must not be served
        // again by the rate limiter as if it were fresh.
        self.last_result = None;
        let result = self.measure_now()?;
        self.last_result = result;
        Ok(result)
    }

    fn max_range(&self) -> Distance {
        self.config.max_range
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Clock advanced by hand (`terrarover-sim` cannot be used here: adapter
    /// crates do not depend on each other, ADR 0002).
    #[derive(Debug, Default)]
    struct TestClock(AtomicU64);

    impl TestClock {
        fn advance(&self, by: Duration) {
            self.0.fetch_add(by.as_nanos() as u64, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_elapsed(Duration::from_nanos(self.0.load(Ordering::SeqCst)))
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Discard,
        Trigger(Duration),
        Wait(Duration),
    }

    /// Scripted pins: returns the queued edges, records the calls.
    #[derive(Debug, Default, Clone)]
    struct FakePins {
        edges: Arc<Mutex<VecDeque<Option<EchoEdge>>>>,
        calls: Arc<Mutex<Vec<Call>>>,
        fail_trigger: bool,
        /// When set and the script is exhausted, every wait returns a stray
        /// falling edge after 1 ms of this clock (noisy echo line).
        noise: Option<Arc<TestClock>>,
    }

    impl FakePins {
        fn script(&self, edges: &[Option<(bool, u64)>]) {
            let mut queue = self.edges.lock().unwrap();
            queue.extend(edges.iter().map(|e| {
                e.map(|(rising, micros)| EchoEdge {
                    rising,
                    timestamp: Duration::from_micros(micros),
                })
            }));
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl EchoPins for FakePins {
        fn discard_pending_edges(&mut self) -> Result<(), BoxedCause> {
            self.calls.lock().unwrap().push(Call::Discard);
            Ok(())
        }

        fn trigger(&mut self, pulse: Duration) -> Result<(), BoxedCause> {
            self.calls.lock().unwrap().push(Call::Trigger(pulse));
            if self.fail_trigger {
                return Err(Box::new(std::io::Error::other("line gone")));
            }
            Ok(())
        }

        fn wait_edge(&mut self, timeout: Duration) -> Result<Option<EchoEdge>, BoxedCause> {
            self.calls.lock().unwrap().push(Call::Wait(timeout));
            if let Some(edge) = self.edges.lock().unwrap().pop_front() {
                return Ok(edge);
            }
            Ok(self.noise.as_ref().map(|clock| {
                clock.advance(Duration::from_millis(1));
                EchoEdge {
                    rising: false,
                    timestamp: Duration::ZERO,
                }
            }))
        }
    }

    fn sensor(pins: &FakePins) -> (HcSr04<FakePins>, Arc<TestClock>) {
        let clock = Arc::new(TestClock::default());
        let shared: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
        (
            HcSr04::new(pins.clone(), HcSr04Config::default(), shared),
            clock,
        )
    }

    #[test]
    fn timeout_and_distance_formulas() {
        let config = HcSr04Config::default();
        // 6 m / 343 m/s = 17.4927 ms.
        assert_eq!(config.echo_timeout(), Duration::from_nanos(17_492_712));
        // 1 ms round trip at 343 m/s = 171.5 mm → 171 mm.
        assert_eq!(
            config.distance_for(Duration::from_millis(1)),
            Distance::from_mm(171)
        );
        assert_eq!(config.distance_for(config.echo_timeout()).as_mm(), 3000);
    }

    #[test]
    fn measures_pulse_between_kernel_timestamps() {
        let pins = FakePins::default();
        // Stray falling edge, then a 1166 µs pulse (≈ 200 mm).
        pins.script(&[Some((false, 50)), Some((true, 400)), Some((false, 1566))]);
        let (mut sensor, _clock) = sensor(&pins);
        assert_eq!(sensor.measure().unwrap(), Some(Distance::from_mm(199)));
        let config = HcSr04Config::default();
        assert_eq!(
            pins.calls(),
            [
                Call::Discard,
                Call::Trigger(Duration::from_micros(10)),
                Call::Wait(config.echo_start_timeout),
                Call::Wait(config.echo_start_timeout),
                Call::Wait(config.echo_timeout()),
            ]
        );
        assert_eq!(sensor.max_range(), Distance::from_mm(3000));
    }

    #[test]
    fn missing_edges_give_none() {
        let pins = FakePins::default();
        pins.script(&[None, Some((true, 0)), None]);
        let (mut sensor, clock) = sensor(&pins);
        assert_eq!(sensor.measure().unwrap(), None, "no rising edge");
        clock.advance(Duration::from_millis(60));
        assert_eq!(sensor.measure().unwrap(), None, "echo never fell");
    }

    #[test]
    fn rate_limit_returns_last_result_without_triggering() {
        let pins = FakePins::default();
        pins.script(&[Some((true, 0)), Some((false, 1000))]);
        let (mut sensor, clock) = sensor(&pins);
        let first = sensor.measure().unwrap();
        assert!(first.is_some());
        let calls = pins.calls().len();
        clock.advance(Duration::from_millis(59));
        assert_eq!(sensor.measure().unwrap(), first);
        assert_eq!(pins.calls().len(), calls, "no new trigger before 60 ms");
        clock.advance(Duration::from_millis(1));
        pins.script(&[None]);
        assert_eq!(sensor.measure().unwrap(), None);
        assert!(pins.calls().len() > calls);
    }

    #[test]
    fn noisy_echo_cannot_exceed_the_timeout() {
        let clock = Arc::new(TestClock::default());
        let pins = FakePins {
            noise: Some(Arc::clone(&clock)),
            ..FakePins::default()
        };
        let shared: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
        let mut sensor = HcSr04::new(pins.clone(), HcSr04Config::default(), shared);
        // Only stray falling edges: no rising edge ever arrives.
        assert_eq!(sensor.measure().unwrap(), None);
        let waits: Vec<Duration> = pins
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Wait(d) => Some(d),
                _ => None,
            })
            .collect();
        // 5 ms start timeout, 1 ms per stray edge: exactly 5 waits, each
        // given only the time left.
        let expected: Vec<Duration> = (1..=5).rev().map(Duration::from_millis).collect();
        assert_eq!(waits, expected);
        assert_eq!(clock.now().elapsed(), Duration::from_millis(5));
    }

    #[test]
    fn gpio_error_is_reported_and_not_cached() {
        let pins = FakePins {
            fail_trigger: true,
            ..FakePins::default()
        };
        let (mut sensor, _clock) = sensor(&pins);
        assert!(matches!(
            sensor.measure(),
            Err(PortError::Communication {
                device: "hc-sr04",
                ..
            })
        ));
        assert_eq!(sensor.measure().unwrap(), None);
    }
}
