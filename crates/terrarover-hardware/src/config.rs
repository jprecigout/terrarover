//! Hardware configuration: pinout, addresses, calibration (`HardwareConfig`).
//!
//! Every value marked "to be confirmed" in `docs/materiel.md` (addresses,
//! channels, GPIO lines, PCB version, polarities, servo centers) is a field
//! here, never a constant in the adapter logic. The defaults are the Freenove
//! reference values; the PCB version has no default because software cannot
//! detect it (`docs/materiel.md` § 5): use [`HardwareConfig::freenove`].
//!
//! With the `serde` feature, every field except `board.pcb_version` may be
//! omitted from the configuration file.

use std::collections::HashSet;
use std::num::NonZeroU8;
use std::path::PathBuf;

use crate::analog::PcbVersion;
use crate::camera::CameraConfig;
use crate::chips::{AdcChannel, I2cAddress, PwmFrequency};
use crate::drivetrain::MotorChannelMap;
use crate::error::ConfigError;
use crate::leds::ColorOrder;
use crate::servo::ServoCalibration;
use crate::ultrasonic::HcSr04Config;

/// Offset of a line on the GPIO chip (equal to the BCM number on a Raspberry Pi).
///
/// Newtype pattern: keeps GPIO offsets apart from other integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct GpioLine(u32);

impl GpioLine {
    /// Line with offset `offset`.
    #[must_use]
    pub const fn new(offset: u32) -> Self {
        Self(offset)
    }

    /// Offset on the chip.
    #[must_use]
    pub const fn offset(self) -> u32 {
        self.0
    }
}

/// Version of the Freenove connection board, which decides how the LEDs are
/// driven (`docs/materiel.md` § 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ConnectVersion {
    /// v1: LEDs on PWM/DMA (`rpi_ws281x`), not supported.
    V1,
    /// v2: LEDs on SPI0 MOSI.
    #[default]
    V2,
}

/// Board identification and device files.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct BoardConfig {
    /// PCB version (mandatory): ADC reference and battery divider.
    pub pcb_version: PcbVersion,
    /// Connection board version.
    #[cfg_attr(feature = "serde", serde(default))]
    pub connect_version: ConnectVersion,
    /// I²C bus device (PCA9685 and ADS7830).
    #[cfg_attr(feature = "serde", serde(default = "BoardConfig::default_i2c_bus"))]
    pub i2c_bus: PathBuf,
    /// GPIO chip device.
    #[cfg_attr(feature = "serde", serde(default = "BoardConfig::default_gpio_chip"))]
    pub gpio_chip: PathBuf,
    /// SPI device driving the LEDs.
    #[cfg_attr(feature = "serde", serde(default = "BoardConfig::default_spi_device"))]
    pub spi_device: PathBuf,
}

impl BoardConfig {
    /// Raspberry Pi 3 / Zero 2 W device files for `pcb_version`.
    #[must_use]
    pub fn new(pcb_version: PcbVersion) -> Self {
        Self {
            pcb_version,
            connect_version: ConnectVersion::default(),
            i2c_bus: Self::default_i2c_bus(),
            gpio_chip: Self::default_gpio_chip(),
            spi_device: Self::default_spi_device(),
        }
    }

    fn default_i2c_bus() -> PathBuf {
        PathBuf::from("/dev/i2c-1")
    }

    fn default_gpio_chip() -> PathBuf {
        PathBuf::from("/dev/gpiochip0")
    }

    fn default_spi_device() -> PathBuf {
        PathBuf::from("/dev/spidev0.0")
    }
}

/// PCA9685 settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct PwmConfig {
    /// I²C address (`0x40`).
    pub address: I2cAddress,
    /// Output frequency, shared by motors and servos (50 Hz).
    pub frequency: PwmFrequency,
}

impl Default for PwmConfig {
    fn default() -> Self {
        Self {
            address: I2cAddress::new_const(0x40),
            frequency: PwmFrequency::SERVO_50_HZ,
        }
    }
}

/// Head servos.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct ServosConfig {
    /// Horizontal servo.
    pub pan: ServoCalibration,
    /// Vertical servo.
    pub tilt: ServoCalibration,
}

impl Default for ServosConfig {
    fn default() -> Self {
        Self {
            pan: ServoCalibration::freenove_pan(),
            tilt: ServoCalibration::freenove_tilt(),
        }
    }
}

/// ADS7830 settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct AnalogConfig {
    /// I²C address (`0x48`).
    pub address: I2cAddress,
    /// Left photoresistor input.
    pub left_light: AdcChannel,
    /// Right photoresistor input.
    pub right_light: AdcChannel,
    /// Battery divider input.
    pub battery: AdcChannel,
    /// Read pairs tried before reporting unstable readings.
    pub max_read_attempts: NonZeroU8,
}

impl Default for AnalogConfig {
    fn default() -> Self {
        Self {
            address: I2cAddress::new_const(0x48),
            left_light: AdcChannel::new_const(0),
            right_light: AdcChannel::new_const(1),
            battery: AdcChannel::new_const(2),
            max_read_attempts: NonZeroU8::new(5).unwrap_or(NonZeroU8::MIN),
        }
    }
}

/// HC-SR04 wiring and timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct UltrasonicConfig {
    /// Trigger output (GPIO27).
    pub trigger_line: GpioLine,
    /// Echo input (GPIO22).
    pub echo_line: GpioLine,
    /// Range and timings.
    pub timing: HcSr04Config,
}

impl Default for UltrasonicConfig {
    fn default() -> Self {
        Self {
            trigger_line: GpioLine(27),
            echo_line: GpioLine(22),
            timing: HcSr04Config::default(),
        }
    }
}

/// IR line-tracking inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct LineConfig {
    /// Left, center and right inputs (GPIO14, 15, 23).
    pub lines: [GpioLine; 3],
    /// `true` if "line detected" is a low level (polarity to be confirmed).
    pub active_low: bool,
    /// Samples per input and per read, majority-voted (rounded up to odd).
    pub samples: NonZeroU8,
}

impl Default for LineConfig {
    fn default() -> Self {
        Self {
            lines: [GpioLine(14), GpioLine(15), GpioLine(23)],
            active_low: false,
            samples: NonZeroU8::new(3).unwrap_or(NonZeroU8::MIN),
        }
    }
}

/// Buzzer output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct BuzzerConfig {
    /// Build the buzzer adapter.
    pub enabled: bool,
    /// Output line (GPIO17).
    pub line: GpioLine,
    /// `true` if the buzzer sounds when the line is high.
    pub active_high: bool,
}

impl Default for BuzzerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            line: GpioLine(17),
            active_high: true,
        }
    }
}

/// WS2812 LED strip on SPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct LedConfig {
    /// Build the LED adapter (needs the connection board v2).
    pub enabled: bool,
    /// Number of LEDs (8).
    pub count: usize,
    /// Colour order (GRB).
    pub order: ColorOrder,
    /// SPI clock in hertz: 6.4 MHz makes one SPI byte last one WS2812 bit
    /// (1.25 µs).
    pub spi_speed_hz: u32,
}

impl Default for LedConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            count: 8,
            order: ColorOrder::Grb,
            spi_speed_hz: 6_400_000,
        }
    }
}

/// Complete hardware description consumed by the `HardwareBuilder`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct HardwareConfig {
    /// Board identification and device files.
    pub board: BoardConfig,
    /// PWM controller.
    #[cfg_attr(feature = "serde", serde(default))]
    pub pwm: PwmConfig,
    /// Motor channels.
    #[cfg_attr(feature = "serde", serde(default))]
    pub motors: MotorChannelMap,
    /// Head servos.
    #[cfg_attr(feature = "serde", serde(default))]
    pub servos: ServosConfig,
    /// Analog converter.
    #[cfg_attr(feature = "serde", serde(default))]
    pub analog: AnalogConfig,
    /// Range finder.
    #[cfg_attr(feature = "serde", serde(default))]
    pub ultrasonic: UltrasonicConfig,
    /// Line-tracking sensors.
    #[cfg_attr(feature = "serde", serde(default))]
    pub line: LineConfig,
    /// Buzzer.
    #[cfg_attr(feature = "serde", serde(default))]
    pub buzzer: BuzzerConfig,
    /// LED strip.
    #[cfg_attr(feature = "serde", serde(default))]
    pub leds: LedConfig,
    /// Camera process.
    #[cfg_attr(feature = "serde", serde(default))]
    pub camera: CameraConfig,
}

/// GPIO lines claimed by the I²C bus (2, 3) and, with SPI enabled, by SPI0
/// (7–11), which must not be used for anything else (`docs/materiel.md` § 6).
const I2C_LINES: [u32; 2] = [2, 3];
const SPI0_LINES: [u32; 5] = [7, 8, 9, 10, 11];

impl HardwareConfig {
    /// Freenove reference configuration for the given PCB version.
    #[must_use]
    pub fn freenove(pcb_version: PcbVersion) -> Self {
        Self {
            board: BoardConfig::new(pcb_version),
            pwm: PwmConfig::default(),
            motors: MotorChannelMap::default(),
            servos: ServosConfig::default(),
            analog: AnalogConfig::default(),
            ultrasonic: UltrasonicConfig::default(),
            line: LineConfig::default(),
            buzzer: BuzzerConfig::default(),
            leds: LedConfig::default(),
            camera: CameraConfig::default(),
        }
    }

    /// Checks the cross-field consistency of the configuration.
    ///
    /// # Errors
    /// The first [`ConfigError`] found: duplicate PWM channel or GPIO line,
    /// reserved line, unsupported LED wiring, inconsistent calibration or
    /// timing.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.motors.validate()?;
        self.servos.pan.validate()?;
        self.servos.tilt.validate()?;
        let mut pwm = HashSet::new();
        for channel in self
            .motors
            .channels()
            .into_iter()
            .chain([self.servos.pan.channel, self.servos.tilt.channel])
        {
            if !pwm.insert(channel) {
                return Err(ConfigError::DuplicatePwmChannel(u8::from(channel)));
            }
        }
        self.validate_analog()?;
        self.validate_gpio()?;
        self.validate_timing()?;
        if self.leds.enabled {
            if self.board.connect_version != ConnectVersion::V2 {
                return Err(ConfigError::Invalid {
                    field: "leds.enabled",
                    reason: "LEDs are only supported on the connection board v2 (SPI)",
                });
            }
            if self.leds.spi_speed_hz == 0 {
                return Err(ConfigError::Invalid {
                    field: "leds.spi_speed_hz",
                    reason: "must be positive",
                });
            }
        }
        Ok(())
    }

    fn validate_analog(&self) -> Result<(), ConfigError> {
        // Both chips sit on the same bus: one address cannot serve both.
        if self.analog.address == self.pwm.address {
            return Err(ConfigError::Invalid {
                field: "analog.address",
                reason: "must differ from pwm.address (same I2C bus)",
            });
        }
        let analog = &self.analog;
        let mut seen = HashSet::new();
        for channel in [analog.left_light, analog.right_light, analog.battery] {
            if !seen.insert(channel) {
                return Err(ConfigError::DuplicateAdcChannel(channel.get()));
            }
        }
        Ok(())
    }

    fn validate_gpio(&self) -> Result<(), ConfigError> {
        let mut lines = vec![self.ultrasonic.trigger_line, self.ultrasonic.echo_line];
        lines.extend(self.line.lines);
        if self.buzzer.enabled {
            lines.push(self.buzzer.line);
        }
        let mut seen: HashSet<u32> = I2C_LINES.into_iter().collect();
        if self.leds.enabled {
            seen.extend(SPI0_LINES);
        }
        for line in lines {
            if !seen.insert(line.offset()) {
                return Err(ConfigError::DuplicateGpioLine(line.offset()));
            }
        }
        Ok(())
    }

    fn validate_timing(&self) -> Result<(), ConfigError> {
        let invalid = |field, reason| Err(ConfigError::Invalid { field, reason });
        let timing = &self.ultrasonic.timing;
        if timing.speed_of_sound_mm_per_s == 0 || timing.max_range.as_mm() == 0 {
            return invalid(
                "ultrasonic.timing",
                "speed of sound and range must be positive",
            );
        }
        if timing.trigger_pulse < std::time::Duration::from_micros(10) {
            return invalid("ultrasonic.timing.trigger_pulse", "must be at least 10 µs");
        }
        let camera = &self.camera;
        if camera.enabled {
            if camera.width == 0 || camera.height == 0 || camera.frames_per_second == 0 {
                return invalid("camera", "width, height and frame rate must be positive");
            }
            if camera.restart_backoff_initial.is_zero()
                || camera.restart_backoff_initial > camera.restart_backoff_max
            {
                return invalid(
                    "camera.restart_backoff_initial",
                    "must be positive and not above restart_backoff_max",
                );
            }
            if camera.max_frame_bytes == 0 {
                return invalid("camera.max_frame_bytes", "must be positive");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::chips::PwmChannel;

    fn config() -> HardwareConfig {
        HardwareConfig::freenove(PcbVersion::V1)
    }

    #[test]
    fn freenove_defaults_are_valid_and_match_materiel_md() {
        let c = config();
        assert_eq!(c.validate(), Ok(()));
        assert_eq!(c.pwm.address.get(), 0x40);
        assert_eq!(c.analog.address.get(), 0x48);
        assert_eq!(c.ultrasonic.trigger_line.offset(), 27);
        assert_eq!(c.ultrasonic.echo_line.offset(), 22);
        assert_eq!(c.line.lines.map(GpioLine::offset), [14, 15, 23]);
        assert_eq!(c.buzzer.line.offset(), 17);
        assert_eq!(u8::from(c.servos.pan.channel), 8);
        assert_eq!(c.servos.tilt.center_pulse.as_micros(), 1611);
        assert_eq!(c.board.i2c_bus, PathBuf::from("/dev/i2c-1"));
    }

    #[test]
    fn duplicate_pwm_channel_between_motor_and_servo() {
        let mut c = config();
        c.servos.tilt.channel = PwmChannel::new_const(3);
        assert_eq!(c.validate(), Err(ConfigError::DuplicatePwmChannel(3)));
    }

    #[test]
    fn duplicate_or_reserved_gpio_lines() {
        let mut c = config();
        c.buzzer.line = GpioLine::new(23);
        assert_eq!(c.validate(), Err(ConfigError::DuplicateGpioLine(23)));
        c.buzzer.enabled = false;
        assert_eq!(c.validate(), Ok(()));
        c.ultrasonic.trigger_line = GpioLine::new(10);
        assert_eq!(c.validate(), Err(ConfigError::DuplicateGpioLine(10)));
        c.leds.enabled = false;
        assert_eq!(c.validate(), Ok(()));
        c.ultrasonic.trigger_line = GpioLine::new(2);
        assert_eq!(c.validate(), Err(ConfigError::DuplicateGpioLine(2)));
    }

    #[test]
    fn analog_address_and_channels_must_be_distinct() {
        let mut c = config();
        c.analog.address = c.pwm.address;
        assert!(matches!(
            c.validate(),
            Err(ConfigError::Invalid {
                field: "analog.address",
                ..
            })
        ));
        let mut c = config();
        c.analog.battery = c.analog.right_light;
        assert_eq!(c.validate(), Err(ConfigError::DuplicateAdcChannel(1)));
    }

    #[test]
    fn leds_need_connect_board_v2() {
        let mut c = config();
        c.board.connect_version = ConnectVersion::V1;
        assert!(matches!(c.validate(), Err(ConfigError::Invalid { .. })));
        c.leds.enabled = false;
        assert_eq!(c.validate(), Ok(()));
    }

    #[test]
    fn timing_checks() {
        let mut c = config();
        c.ultrasonic.timing.trigger_pulse = Duration::from_micros(5);
        assert!(c.validate().is_err());
        let mut c = config();
        c.camera.restart_backoff_initial = Duration::from_secs(60);
        assert!(c.validate().is_err());
        c.camera.enabled = false;
        assert_eq!(c.validate(), Ok(()));
    }
}
