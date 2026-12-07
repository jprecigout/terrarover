//! [`EmergencyStop`] adapter: cuts every PCA9685 output in one I²C write.
//!
//! ADR 0007 requires a path that shares no user-space lock with the regular
//! adapters: on the rover, [`PcaEmergencyStop`] owns its **own** `/dev/i2c-1`
//! descriptor (opened by the builder), not a [`crate::bus::SharedI2c`] clone.
//! It never reconfigures the chip: it only writes `ALL_LED_OFF_H = 0x10`.

use std::sync::{Mutex, PoisonError};

use embedded_hal::i2c::I2c;
use terrarover_core::ports::{EmergencyStop, PortError};

use crate::chips::Pca9685;
use crate::error::communication;

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "pca9685-emergency";

/// [`EmergencyStop`] on a dedicated PCA9685 handle.
///
/// Adapter pattern. The internal mutex only serialises concurrent
/// `cut_all` calls (the port takes `&self` and is shared between the
/// supervisor and the main thread); it is never taken by another adapter.
#[derive(Debug)]
pub struct PcaEmergencyStop<I2C> {
    pca: Mutex<Pca9685<I2C>>,
}

impl<I2C: I2c> PcaEmergencyStop<I2C> {
    /// Wraps a handle created with [`Pca9685::attach`] on a dedicated bus.
    #[must_use]
    pub fn new(pca: Pca9685<I2C>) -> Self {
        Self {
            pca: Mutex::new(pca),
        }
    }
}

impl<I2C: I2c + Send> EmergencyStop for PcaEmergencyStop<I2C> {
    fn cut_all(&self) -> Result<(), PortError> {
        // A poisoned lock must not prevent the cut-off.
        let mut pca = self.pca.lock().unwrap_or_else(PoisonError::into_inner);
        pca.all_off()
            .map_err(|error| communication(DEVICE, "write ALL_LED_OFF_H", &error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips::{I2cAddress, PwmFrequency};
    use embedded_hal::i2c::ErrorKind;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    #[test]
    fn cut_all_writes_all_led_off_and_is_idempotent() {
        let mut i2c = Mock::new(&[
            Transaction::write(0x40, vec![0xFD, 0x10]),
            Transaction::write(0x40, vec![0xFD, 0x10]),
            Transaction::write(0x40, vec![0xFD, 0x10]).with_error(ErrorKind::Other),
        ]);
        let stop = PcaEmergencyStop::new(Pca9685::attach(
            i2c.clone(),
            I2cAddress::new_const(0x40),
            PwmFrequency::SERVO_50_HZ,
        ));
        stop.cut_all().unwrap();
        stop.cut_all().unwrap();
        assert!(matches!(
            stop.cut_all(),
            Err(PortError::Communication {
                device: "pca9685-emergency",
                ..
            })
        ));
        i2c.done();
    }

    #[test]
    fn is_shareable_between_threads() {
        fn assert_port<T: EmergencyStop + 'static>() {}
        assert_port::<PcaEmergencyStop<Mock>>();
    }
}
