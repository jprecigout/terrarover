//! [`Buzzer`] adapter on one GPIO output (active buzzer, GPIO17 on the kit).
//!
//! Generic over the `embedded-hal` [`OutputPin`] trait so that the polarity
//! logic is tested with a mock pin; on the rover the pin is a
//! `gpiocdev`-backed `gpio::CdevOutput`.

use embedded_hal::digital::OutputPin;
use terrarover_core::ports::{Buzzer, PortError};

use crate::error::communication;

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "gpio-buzzer";

/// [`Buzzer`] on a GPIO output.
///
/// Adapter pattern, and RAII: dropping it silences the buzzer.
#[derive(Debug)]
pub struct GpioBuzzer<P: OutputPin> {
    pin: P,
    active_high: bool,
}

impl<P: OutputPin> GpioBuzzer<P> {
    /// Creates the adapter. `active_high` is `true` on the kit (sound when the
    /// line is high, `docs/materiel.md` § 6). The pin should be requested in
    /// the inactive state; nothing is written here.
    #[must_use]
    pub fn new(pin: P, active_high: bool) -> Self {
        Self { pin, active_high }
    }

    fn drive(&mut self, active: bool) -> Result<(), P::Error> {
        // XOR with the polarity: high when (active and active-high) or
        // (inactive and active-low).
        if active == self.active_high {
            self.pin.set_high()
        } else {
            self.pin.set_low()
        }
    }
}

impl<P: OutputPin + Send> Buzzer for GpioBuzzer<P> {
    fn set_active(&mut self, active: bool) -> Result<(), PortError> {
        self.drive(active)
            .map_err(|error| communication(DEVICE, "drive buzzer line", &error))
    }
}

impl<P: OutputPin> Drop for GpioBuzzer<P> {
    /// Silences the buzzer; errors are logged, never propagated.
    fn drop(&mut self) {
        if let Err(error) = self.drive(false) {
            tracing::warn!(?error, "could not silence the buzzer on drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_mock::eh1::digital::{Mock, State, Transaction};

    #[test]
    fn active_high_buzzer() {
        let mut pin = Mock::new(&[
            Transaction::set(State::High),
            Transaction::set(State::Low),
            // Drop.
            Transaction::set(State::Low),
        ]);
        let mut buzzer = GpioBuzzer::new(pin.clone(), true);
        buzzer.set_active(true).unwrap();
        buzzer.set_active(false).unwrap();
        drop(buzzer);
        pin.done();
    }

    #[test]
    fn active_low_buzzer() {
        let mut pin = Mock::new(&[Transaction::set(State::Low), Transaction::set(State::High)]);
        let mut buzzer = GpioBuzzer::new(pin.clone(), false);
        buzzer.set_active(true).unwrap();
        drop(buzzer);
        pin.done();
    }
}
