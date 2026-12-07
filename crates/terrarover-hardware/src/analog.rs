//! [`BatteryMonitor`] and [`LightSensor`] adapters on the ADS7830.
//!
//! Conversion (`docs/materiel.md` § 5): `V = raw / 255 × Vref × k`, where the
//! reference `Vref` and the battery divider factor `k` depend on the PCB
//! version, which software cannot detect and therefore comes from the
//! configuration (`board.pcb_version`). Computed in integer millivolts.

use embedded_hal::i2c::I2c;
use terrarover_core::ports::{BatteryMonitor, LightReading, LightSensor, PortError};
use terrarover_core::units::Voltage;

use crate::chips::{AdcChannel, Ads7830, Ads7830Error};
use crate::error::communication;

/// Version of the Freenove "4WD Smart Car Board" (printed on the PCB, to be
/// checked, `docs/materiel.md` § 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum PcbVersion {
    /// PCB v1: ADC reference 3.3 V, battery divider ×3.
    V1,
    /// PCB v2: ADC reference 5.2 V, battery divider ×2.
    V2,
}

impl PcbVersion {
    /// Scale of the photoresistor inputs (no divider).
    #[must_use]
    pub const fn light_scale(self) -> AdcScale {
        AdcScale {
            reference: self.reference(),
            divider: 1,
        }
    }

    /// Scale of the battery input (reference and divider factor).
    #[must_use]
    pub const fn battery_scale(self) -> AdcScale {
        AdcScale {
            reference: self.reference(),
            divider: match self {
                Self::V1 => 3,
                Self::V2 => 2,
            },
        }
    }

    const fn reference(self) -> Voltage {
        match self {
            Self::V1 => Voltage::from_millivolts(3300),
            Self::V2 => Voltage::from_millivolts(5200),
        }
    }
}

/// Conversion from an 8-bit ADC code to a voltage at the board input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdcScale {
    /// Voltage of the full-scale code (255).
    pub reference: Voltage,
    /// Factor of the resistor divider in front of the ADC input (1 = none).
    pub divider: u32,
}

impl AdcScale {
    /// `raw / 255 × reference × divider`, rounded to the millivolt.
    #[must_use]
    pub fn to_voltage(self, raw: u8) -> Voltage {
        // Largest product: 255 × u32 reference × divider could overflow u32,
        // hence u64; adding half the divisor rounds to the nearest millivolt.
        let numerator =
            u64::from(raw) * u64::from(self.reference.as_millivolts()) * u64::from(self.divider);
        let millivolts = (numerator + 127) / 255;
        Voltage::from_millivolts(u32::try_from(millivolts).unwrap_or(u32::MAX))
    }
}

/// Maps an ADS7830 error to the port error of `device`.
fn map_error<E: std::fmt::Debug>(device: &'static str, error: Ads7830Error<E>) -> PortError {
    match error {
        Ads7830Error::Bus(bus) => communication(device, "read ADC channel", &bus),
        Ads7830Error::Unstable { .. } => PortError::InvalidData {
            device,
            reason: "ADC readings did not stabilise",
        },
    }
}

/// [`BatteryMonitor`] on one ADS7830 channel.
///
/// Adapter pattern: ADC code → battery [`Voltage`] (unfiltered, the domain
/// filters the sag due to motor current).
#[derive(Debug)]
pub struct AdcBattery<I2C> {
    adc: Ads7830<I2C>,
    channel: AdcChannel,
    scale: AdcScale,
}

impl<I2C: I2c> AdcBattery<I2C> {
    /// Device name reported in [`PortError`]s.
    pub const DEVICE: &'static str = "ads7830-battery";

    /// Creates the adapter; `scale` normally comes from
    /// [`PcbVersion::battery_scale`].
    #[must_use]
    pub fn new(adc: Ads7830<I2C>, channel: AdcChannel, scale: AdcScale) -> Self {
        Self {
            adc,
            channel,
            scale,
        }
    }
}

impl<I2C: I2c + Send> BatteryMonitor for AdcBattery<I2C> {
    fn voltage(&mut self) -> Result<Voltage, PortError> {
        let raw = self
            .adc
            .read(self.channel)
            .map_err(|e| map_error(Self::DEVICE, e))?;
        Ok(self.scale.to_voltage(raw))
    }
}

/// [`LightSensor`] on two ADS7830 channels (left and right photoresistors).
///
/// Adapter pattern: ADC codes → [`LightReading`].
#[derive(Debug)]
pub struct AdcLightSensor<I2C> {
    adc: Ads7830<I2C>,
    left: AdcChannel,
    right: AdcChannel,
    scale: AdcScale,
}

impl<I2C: I2c> AdcLightSensor<I2C> {
    /// Device name reported in [`PortError`]s.
    pub const DEVICE: &'static str = "ads7830-light";

    /// Creates the adapter; `scale` normally comes from
    /// [`PcbVersion::light_scale`].
    #[must_use]
    pub fn new(adc: Ads7830<I2C>, left: AdcChannel, right: AdcChannel, scale: AdcScale) -> Self {
        Self {
            adc,
            left,
            right,
            scale,
        }
    }
}

impl<I2C: I2c + Send> LightSensor for AdcLightSensor<I2C> {
    fn read(&mut self) -> Result<LightReading, PortError> {
        let left = self
            .adc
            .read(self.left)
            .map_err(|e| map_error(Self::DEVICE, e))?;
        let right = self
            .adc
            .read(self.right)
            .map_err(|e| map_error(Self::DEVICE, e))?;
        Ok(LightReading {
            left: self.scale.to_voltage(left),
            right: self.scale.to_voltage(right),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU8;

    use super::*;
    use crate::chips::I2cAddress;
    use embedded_hal::i2c::ErrorKind;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    const ADDR: u8 = 0x48;

    fn adc(i2c: &Mock) -> Ads7830<Mock> {
        Ads7830::new(
            i2c.clone(),
            I2cAddress::new_const(ADDR),
            NonZeroU8::new(2).unwrap(),
        )
    }

    #[test]
    fn scales_follow_pcb_version() {
        // Full scale of the battery input: 9.9 V (v1) and 10.4 V (v2).
        assert_eq!(
            PcbVersion::V1.battery_scale().to_voltage(255),
            Voltage::from_millivolts(9900)
        );
        assert_eq!(
            PcbVersion::V2.battery_scale().to_voltage(255),
            Voltage::from_millivolts(10_400)
        );
        // 200 / 255 × 3.3 V = 2.588 V.
        assert_eq!(
            PcbVersion::V1.light_scale().to_voltage(200),
            Voltage::from_millivolts(2588)
        );
        assert_eq!(
            PcbVersion::V2.light_scale().to_voltage(0),
            Voltage::default()
        );
    }

    #[test]
    fn battery_reads_channel_two() {
        let mut i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0x94], vec![180]),
            Transaction::write_read(ADDR, vec![0x94], vec![180]),
        ]);
        let mut battery = AdcBattery::new(
            adc(&i2c),
            AdcChannel::new_const(2),
            PcbVersion::V2.battery_scale(),
        );
        // 180 / 255 × 5.2 V × 2 = 7.341 V.
        assert_eq!(battery.voltage().unwrap(), Voltage::from_millivolts(7341));
        i2c.done();
    }

    #[test]
    fn light_reads_both_channels() {
        let mut i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0x84], vec![51]),
            Transaction::write_read(ADDR, vec![0x84], vec![51]),
            Transaction::write_read(ADDR, vec![0xC4], vec![255]),
            Transaction::write_read(ADDR, vec![0xC4], vec![255]),
        ]);
        let mut light = AdcLightSensor::new(
            adc(&i2c),
            AdcChannel::new_const(0),
            AdcChannel::new_const(1),
            PcbVersion::V1.light_scale(),
        );
        let reading = light.read().unwrap();
        assert_eq!(reading.left, Voltage::from_millivolts(660));
        assert_eq!(reading.right, Voltage::from_millivolts(3300));
        i2c.done();
    }

    #[test]
    fn errors_are_mapped() {
        let mut i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0x94], vec![0]).with_error(ErrorKind::Other),
            Transaction::write_read(ADDR, vec![0x94], vec![1]),
            Transaction::write_read(ADDR, vec![0x94], vec![2]),
            Transaction::write_read(ADDR, vec![0x94], vec![3]),
            Transaction::write_read(ADDR, vec![0x94], vec![4]),
        ]);
        let mut battery = AdcBattery::new(
            adc(&i2c),
            AdcChannel::new_const(2),
            PcbVersion::V1.battery_scale(),
        );
        assert!(matches!(
            battery.voltage(),
            Err(PortError::Communication {
                device: "ads7830-battery",
                ..
            })
        ));
        assert!(matches!(
            battery.voltage(),
            Err(PortError::InvalidData { .. })
        ));
        i2c.done();
    }
}
