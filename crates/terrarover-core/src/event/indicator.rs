//! Buzzer and LED signalling, driven by rover events (ADR 0012).

use crate::event::{IndicatorRequest, RoverEvent, RoverObserver};
use crate::ports::{Buzzer, LedStrip, PortError};
use crate::state::RoverState;
use crate::units::Rgb;

/// Indicator ports handed to [`IndicatorObserver`], kept out of
/// [`RoverPorts`](crate::rover::RoverPorts) on purpose (ADR 0012).
#[derive(Default)]
pub struct IndicatorPorts {
    /// Buzzer, if fitted.
    pub buzzer: Option<Box<dyn Buzzer>>,
    /// LED strip, if fitted.
    pub leds: Option<Box<dyn LedStrip>>,
}

impl std::fmt::Debug for IndicatorPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndicatorPorts")
            .field("buzzer", &self.buzzer.is_some())
            .field("leds", &self.leds.is_some())
            .finish()
    }
}

/// Sole owner of the buzzer and LED strip: turns rover events into sound
/// and light.
///
/// Observer pattern: concrete [`RoverObserver`]. It arbitrates between
/// operator requests ([`RoverEvent::IndicatorRequested`]) and state signals:
/// while the rover is halted the LEDs show red whatever the operator asked;
/// the operator's choice is restored when the halt is resumed. In
/// `ShuttingDown` everything is turned off and further requests are ignored.
///
/// RAII pattern: dropping the observer turns buzzer and LEDs off.
///
/// Port errors are logged and never affect the rover; the output is retried
/// on the next event.
pub struct IndicatorObserver {
    buzzer: Option<Box<dyn Buzzer>>,
    leds: Option<Box<dyn LedStrip>>,
    /// Pre-allocated LED frame, so that no allocation happens per event.
    frame: Vec<Rgb>,
    operator_buzzer: bool,
    operator_leds: Rgb,
    halted: bool,
    shut_down: bool,
    applied_buzzer: Option<bool>,
    applied_leds: Option<Rgb>,
}

impl IndicatorObserver {
    /// Takes ownership of the indicator ports. Nothing is written until the
    /// first event.
    #[must_use]
    pub fn new(ports: IndicatorPorts) -> Self {
        let led_count = ports.leds.as_ref().map_or(0, |leds| leds.led_count());
        Self {
            buzzer: ports.buzzer,
            leds: ports.leds,
            frame: vec![Rgb::OFF; led_count],
            operator_buzzer: false,
            operator_leds: Rgb::OFF,
            halted: false,
            shut_down: false,
            applied_buzzer: None,
            applied_leds: None,
        }
    }

    /// Buzzer state wanted given the current situation.
    fn desired_buzzer(&self) -> bool {
        !self.shut_down && self.operator_buzzer
    }

    /// LED color wanted given the current situation (state signals first).
    fn desired_leds(&self) -> Rgb {
        if self.shut_down {
            Rgb::OFF
        } else if self.halted {
            Rgb::RED
        } else {
            self.operator_leds
        }
    }

    /// Writes the outputs that differ from what was last applied.
    fn apply(&mut self) {
        let buzzer_on = self.desired_buzzer();
        if let Some(buzzer) = self.buzzer.as_mut()
            && self.applied_buzzer != Some(buzzer_on)
        {
            self.applied_buzzer =
                log_failure("buzzer", buzzer.set_active(buzzer_on)).then_some(buzzer_on);
        }

        let color = self.desired_leds();
        if let Some(leds) = self.leds.as_mut()
            && self.applied_leds != Some(color)
        {
            self.frame.fill(color);
            self.applied_leds = log_failure("leds", leds.write(&self.frame)).then_some(color);
        }
    }
}

/// Logs a failed indicator write; returns `true` on success.
fn log_failure(what: &str, result: Result<(), PortError>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, indicator = what, "indicator write failed");
            false
        }
    }
}

impl RoverObserver for IndicatorObserver {
    fn on_event(&mut self, event: &RoverEvent) {
        match event {
            RoverEvent::StateChanged { to, .. } => {
                self.halted = to.is_halted();
                if *to == RoverState::ShuttingDown {
                    self.shut_down = true;
                }
            }
            RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(on)) => {
                self.operator_buzzer = *on;
            }
            RoverEvent::IndicatorRequested(IndicatorRequest::Leds(color)) => {
                self.operator_leds = *color;
            }
            // Telemetry and other events cannot change the outputs, but
            // they still give a chance to retry a failed write.
            _ => {}
        }
        self.apply();
    }
}

impl Drop for IndicatorObserver {
    /// Turns everything off; errors are logged, never propagated (a panic in
    /// `drop` during unwinding would abort the process).
    fn drop(&mut self) {
        if let Some(buzzer) = self.buzzer.as_mut() {
            log_failure("buzzer", buzzer.set_active(false));
        }
        if let Some(leds) = self.leds.as_mut() {
            self.frame.fill(Rgb::OFF);
            log_failure("leds", leds.write(&self.frame));
        }
    }
}

impl std::fmt::Debug for IndicatorObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndicatorObserver")
            .field("operator_buzzer", &self.operator_buzzer)
            .field("operator_leds", &self.operator_leds)
            .field("halted", &self.halted)
            .field("shut_down", &self.shut_down)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HaltReason;
    use crate::units::Timestamp;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Log {
        buzzer: Vec<bool>,
        leds: Vec<Vec<Rgb>>,
        fail: bool,
    }

    struct FakeBuzzer(Arc<Mutex<Log>>);
    impl Buzzer for FakeBuzzer {
        fn set_active(&mut self, active: bool) -> Result<(), PortError> {
            let mut log = self.0.lock().unwrap();
            if log.fail {
                return Err(PortError::Unavailable { device: "buzzer" });
            }
            log.buzzer.push(active);
            Ok(())
        }
    }

    struct FakeLeds(Arc<Mutex<Log>>);
    impl LedStrip for FakeLeds {
        fn led_count(&self) -> usize {
            2
        }
        fn write(&mut self, colors: &[Rgb]) -> Result<(), PortError> {
            self.0.lock().unwrap().leds.push(colors.to_vec());
            Ok(())
        }
    }

    fn observer() -> (IndicatorObserver, Arc<Mutex<Log>>) {
        let log = Arc::new(Mutex::new(Log::default()));
        let obs = IndicatorObserver::new(IndicatorPorts {
            buzzer: Some(Box::new(FakeBuzzer(Arc::clone(&log)))),
            leds: Some(Box::new(FakeLeds(Arc::clone(&log)))),
        });
        (obs, log)
    }

    fn changed(to: RoverState) -> RoverEvent {
        RoverEvent::StateChanged {
            from: RoverState::Idle,
            to,
            at: Timestamp::default(),
        }
    }

    #[test]
    fn operator_requests_are_applied() {
        let (mut obs, log) = observer();
        let blue = Rgb::new(0, 0, 255);
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Leds(
            blue,
        )));
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
        let log = log.lock().unwrap();
        assert_eq!(log.leds.last().unwrap(), &vec![blue, blue]);
        assert_eq!(log.buzzer.last(), Some(&true));
    }

    #[test]
    fn halt_overrides_operator_color_until_resumed() {
        let (mut obs, log) = observer();
        let blue = Rgb::new(0, 0, 255);
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Leds(
            blue,
        )));
        obs.on_event(&changed(RoverState::Halted(HaltReason::EmergencyStop)));
        assert_eq!(log.lock().unwrap().leds.last().unwrap()[0], Rgb::RED);
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Leds(
            Rgb::new(0, 255, 0),
        )));
        assert_eq!(log.lock().unwrap().leds.last().unwrap()[0], Rgb::RED);
        obs.on_event(&changed(RoverState::Idle));
        assert_eq!(
            log.lock().unwrap().leds.last().unwrap()[0],
            Rgb::new(0, 255, 0)
        );
    }

    #[test]
    fn shutdown_turns_off_and_ignores_requests() {
        let (mut obs, log) = observer();
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
        obs.on_event(&changed(RoverState::ShuttingDown));
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
        let log = log.lock().unwrap();
        assert_eq!(log.buzzer.last(), Some(&false));
        assert_eq!(log.leds.last().unwrap()[0], Rgb::OFF);
    }

    #[test]
    fn drop_turns_everything_off() {
        let (mut obs, log) = observer();
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
        drop(obs);
        assert_eq!(log.lock().unwrap().buzzer.last(), Some(&false));
    }

    #[test]
    fn failed_write_is_retried_on_next_event() {
        let (mut obs, log) = observer();
        log.lock().unwrap().fail = true;
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
        assert!(log.lock().unwrap().buzzer.is_empty());
        log.lock().unwrap().fail = false;
        obs.on_event(&RoverEvent::BatteryLow(
            crate::units::Voltage::from_millivolts(6700),
        ));
        assert_eq!(log.lock().unwrap().buzzer.last(), Some(&true));
    }

    #[test]
    fn works_without_ports() {
        let mut obs = IndicatorObserver::new(IndicatorPorts::default());
        obs.on_event(&RoverEvent::IndicatorRequested(IndicatorRequest::Buzzer(
            true,
        )));
    }
}
