//! Linux hardware adapters of TerraRover (Raspberry Pi 3 / Zero 2 W with the
//! Freenove "4WD Smart Car Board").
//!
//! Each adapter implements a port of `terrarover_core::ports` (hexagonal
//! architecture, ADR 0001); the core never sees this crate.
//!
//! | Module | Content |
//! |---|---|
//! | [`chips`] | Generic PCA9685 and ADS7830 drivers on `embedded-hal` 1.x, hardware newtypes |
//! | [`bus`] | [`bus::SharedI2c`], one I²C bus shared by several adapters |
//! | [`drivetrain`] | [`drivetrain::PcaDrivetrain`] (`Drivetrain`) |
//! | [`servo`] | [`servo::PcaServo`] (`Servo`) |
//! | [`analog`] | [`analog::AdcBattery`] (`BatteryMonitor`), [`analog::AdcLightSensor`] (`LightSensor`) |
//! | [`ultrasonic`] | [`ultrasonic::HcSr04`] (`DistanceSensor`) |
//! | [`line`](mod@line) | [`line::IrLineSensor`] (`LineSensor`) |
//! | [`buzzer`] | [`buzzer::GpioBuzzer`] (`Buzzer`) |
//! | [`leds`] | [`leds::SpiWs2812`] (`LedStrip`) |
//! | [`emergency`] | [`emergency::PcaEmergencyStop`] (`EmergencyStop`) |
//! | [`camera`] | `RpicamCamera` (`Camera`), `rpicam-vid` arguments, MJPEG splitter |
//! | [`config`] | [`config::HardwareConfig`] |
//! | `gpio`, `builder` | `gpiocdev` lines and `HardwareBuilder` (feature `linux`) |
//!
//! # Features
//!
//! - `linux` (default): Linux back-ends — `linux-embedded-hal` (I²C, SPI),
//!   `gpiocdev` (GPIO), `rustix` (signals to the camera process), the
//!   `rpicam-vid` adapter and the `HardwareBuilder`. Without it, the crate
//!   still builds the driver and adapter logic, generic over `embedded-hal`,
//!   which the unit tests exercise with `embedded-hal-mock` on any PC.
//! - `serde`: `Serialize`/`Deserialize` on the configuration.
//!
//! Hardware values come from `docs/materiel.md`; every value still to be
//! confirmed there is a configuration field.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(all(feature = "linux", not(target_os = "linux")))]
compile_error!("the `linux` feature of terrarover-hardware requires a Linux target");

pub mod analog;
pub mod bus;
pub mod buzzer;
pub mod camera;
pub mod chips;
pub mod config;
pub mod drivetrain;
pub mod emergency;
pub mod error;
pub mod leds;
pub mod line;
pub mod servo;
pub mod ultrasonic;

#[cfg(feature = "linux")]
pub mod builder;
#[cfg(feature = "linux")]
pub mod gpio;

pub use config::HardwareConfig;
pub use error::ConfigError;

#[cfg(feature = "linux")]
pub use builder::{HardwareBuilder, HardwarePorts};
#[cfg(feature = "linux")]
pub use error::BuildError;
