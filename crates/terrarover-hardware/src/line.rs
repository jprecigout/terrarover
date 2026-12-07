//! [`LineSensor`] adapter on the three IR line-tracking inputs.
//!
//! - **Polarity** (`docs/materiel.md` § 6): whether "line detected" is a high
//!   or a low level is still to be confirmed, so it is a configuration flag
//!   (`active_low`); the domain only sees `true` = line detected.
//! - **Debounce**: Freenove reads through `gpiozero.LineSensor`, which averages
//!   a queue of samples. Here each [`LineSensor::read`] takes an odd number of
//!   consecutive samples per input and keeps the majority, which rejects an
//!   isolated glitch without a background thread.
//! - The GPIO14/15 conflict with the serial console is checked when the lines
//!   are requested (see the `gpio` module), not here.

use std::num::NonZeroU8;

use embedded_hal::digital::InputPin;
use terrarover_core::ports::{LineReading, LineSensor, PortError};

use crate::error::communication;

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "ir-line";

/// [`LineSensor`] on three GPIO inputs (left, center, right).
///
/// Adapter pattern: electrical levels → [`LineReading`].
#[derive(Debug)]
pub struct IrLineSensor<P: InputPin> {
    pins: [P; 3],
    active_low: bool,
    samples: NonZeroU8,
}

impl<P: InputPin> IrLineSensor<P> {
    /// Creates the adapter from the `[left, center, right]` inputs.
    ///
    /// `samples` is rounded up to the next odd number so that the majority
    /// vote never ties.
    #[must_use]
    pub fn new(pins: [P; 3], active_low: bool, samples: NonZeroU8) -> Self {
        let odd = samples.get() | 1;
        Self {
            pins,
            active_low,
            // `x | 1` is never zero.
            samples: NonZeroU8::new(odd).unwrap_or(NonZeroU8::MIN),
        }
    }

    /// Majority-voted "line detected" state of input `index`.
    fn detected(&mut self, index: usize) -> Result<bool, P::Error> {
        let mut high = 0_u8;
        for _ in 0..self.samples.get() {
            if self.pins[index].is_high()? {
                high += 1;
            }
        }
        let mostly_high = high > self.samples.get() / 2;
        // Line detected = active level; active level = low when active_low.
        Ok(mostly_high != self.active_low)
    }
}

impl<P: InputPin + Send> LineSensor for IrLineSensor<P> {
    fn read(&mut self) -> Result<LineReading, PortError> {
        let mut states = [false; 3];
        for (index, state) in states.iter_mut().enumerate() {
            *state = self
                .detected(index)
                .map_err(|error| communication(DEVICE, "read IR input", &error))?;
        }
        Ok(LineReading::new(states[0], states[1], states[2]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_mock::eh1::digital::{Mock, State, Transaction};

    fn pin(levels: &[State]) -> Mock {
        let expectations: Vec<Transaction> = levels.iter().map(|s| Transaction::get(*s)).collect();
        Mock::new(&expectations)
    }

    fn samples(n: u8) -> NonZeroU8 {
        NonZeroU8::new(n).unwrap()
    }

    #[test]
    fn active_high_single_sample() {
        let mut pins = [pin(&[State::High]), pin(&[State::Low]), pin(&[State::High])];
        let mut sensor = IrLineSensor::new(pins.clone(), false, samples(1));
        assert_eq!(sensor.read().unwrap(), LineReading::new(true, false, true));
        pins.iter_mut().for_each(Mock::done);
    }

    #[test]
    fn active_low_inverts() {
        let mut pins = [pin(&[State::High]), pin(&[State::Low]), pin(&[State::Low])];
        let mut sensor = IrLineSensor::new(pins.clone(), true, samples(1));
        assert_eq!(sensor.read().unwrap(), LineReading::new(false, true, true));
        pins.iter_mut().for_each(Mock::done);
    }

    #[test]
    fn majority_vote_rejects_glitches() {
        // Two samples requested: rounded up to three.
        let mut pins = [
            pin(&[State::High, State::Low, State::High]),
            pin(&[State::Low, State::Low, State::High]),
            pin(&[State::Low, State::High, State::Low]),
        ];
        let mut sensor = IrLineSensor::new(pins.clone(), false, samples(2));
        assert_eq!(sensor.read().unwrap(), LineReading::new(true, false, false));
        pins.iter_mut().for_each(Mock::done);
    }

    #[test]
    fn read_error_is_mapped() {
        use embedded_hal_mock::eh1::MockError;
        use std::io::ErrorKind;
        let mut pins = [
            Mock::new(&[
                Transaction::get(State::High).with_error(MockError::Io(ErrorKind::NotConnected))
            ]),
            pin(&[]),
            pin(&[]),
        ];
        let mut sensor = IrLineSensor::new(pins.clone(), false, samples(1));
        assert!(matches!(
            sensor.read(),
            Err(PortError::Communication {
                device: "ir-line",
                ..
            })
        ));
        pins.iter_mut().for_each(Mock::done);
    }
}
