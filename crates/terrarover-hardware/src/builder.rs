//! Construction of every hardware adapter from a [`HardwareConfig`].
//!
//! Order imposed by the hardware (see `docs/design-patterns.md`, § 8):
//! 1. validate the configuration;
//! 2. open the I²C bus once and share it ([`SharedI2c`]);
//! 3. initialise the PCA9685 (outputs off, 50 Hz) **before** creating the
//!    motor and servo adapters, which receive the [`TripFlag`];
//! 4. create the ADC adapters with the scales of the PCB version;
//! 5. request the GPIO lines (busy lines, e.g. the serial console on
//!    GPIO14/15, are refused with an explicit error);
//! 6. open the SPI device for the LEDs (connection board v2 only);
//! 7. open a **second**, dedicated I²C descriptor for the emergency stop
//!    (ADR 0007);
//! 8. create the camera adapter (not started).

use std::path::Path;
use std::sync::Arc;

use linux_embedded_hal::spidev::{SpiModeFlags, SpidevOptions};
use linux_embedded_hal::{Delay, I2cdev, SpidevDevice};
use terrarover_core::RoverPorts;
use terrarover_core::event::IndicatorPorts;
use terrarover_core::ports::{Buzzer, Camera, Clock, LedStrip, MonotonicClock};
use terrarover_core::safety::TripFlag;

use crate::analog::{AdcBattery, AdcLightSensor};
use crate::bus::SharedI2c;
use crate::buzzer::GpioBuzzer;
use crate::camera::RpicamCamera;
use crate::chips::{Ads7830, Pca9685};
use crate::config::HardwareConfig;
use crate::drivetrain::PcaDrivetrain;
use crate::emergency::PcaEmergencyStop;
use crate::error::{BuildError, communication};
use crate::gpio::{CdevEchoPins, CdevInput, CdevOutput};
use crate::leds::SpiWs2812;
use crate::line::IrLineSensor;
use crate::servo::PcaServo;
use crate::ultrasonic::HcSr04;

/// I²C bus shared by the regular adapters on the rover.
pub type LinuxI2c = SharedI2c<I2cdev>;

/// Everything the builder produces.
pub struct HardwarePorts {
    /// Ports owned by the `Rover` facade.
    pub rover: RoverPorts,
    /// Buzzer and LEDs, owned by the `IndicatorObserver` (ADR 0012).
    pub indicators: IndicatorPorts,
    /// Camera (not started), shared with the video server; `None` when
    /// disabled in the configuration.
    pub camera: Option<Arc<dyn Camera>>,
}

impl std::fmt::Debug for HardwarePorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardwarePorts")
            .field("indicators", &self.indicators)
            .field("camera", &self.camera.is_some())
            .finish_non_exhaustive()
    }
}

/// Builds and wires the Linux adapters.
///
/// Builder pattern: the construction order and the shared resources (one I²C
/// bus, one PCA9685 initialisation, the [`TripFlag`], a separate descriptor
/// for the emergency stop) are encoded once here, keeping `main` short.
///
/// ```no_run
/// use std::sync::Arc;
/// use terrarover_core::safety::TripFlag;
/// use terrarover_hardware::analog::PcbVersion;
/// use terrarover_hardware::builder::HardwareBuilder;
/// use terrarover_hardware::config::HardwareConfig;
///
/// let trip_flag = Arc::new(TripFlag::new());
/// let ports = HardwareBuilder::new(HardwareConfig::freenove(PcbVersion::V1), trip_flag)
///     .build()?;
/// # Ok::<(), terrarover_hardware::error::BuildError>(())
/// ```
pub struct HardwareBuilder {
    config: HardwareConfig,
    trip_flag: Arc<TripFlag>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for HardwareBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardwareBuilder")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl HardwareBuilder {
    /// Starts a build. `trip_flag` is the one shared with the supervisor
    /// (ADR 0011); the clock defaults to [`MonotonicClock`].
    #[must_use]
    pub fn new(config: HardwareConfig, trip_flag: Arc<TripFlag>) -> Self {
        Self {
            config,
            trip_flag,
            clock: Arc::new(MonotonicClock::new()),
        }
    }

    /// Uses `clock` for the rover, the ultrasonic rate limit and the frame
    /// timestamps (the runtime should pass the clock it uses everywhere).
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Opens the devices and creates every adapter.
    ///
    /// On failure, the adapters already created are dropped, which stops the
    /// motors (RAII) and releases the lines.
    ///
    /// # Errors
    /// [`BuildError`]: invalid configuration, device file that cannot be
    /// opened, busy GPIO line, or chip not answering during initialisation.
    pub fn build(self) -> Result<HardwarePorts, BuildError> {
        let config = &self.config;
        config.validate()?;
        let board = &config.board;

        // 2-3. Shared bus and PCA9685 initialisation.
        let bus = SharedI2c::new(open_i2c(&board.i2c_bus)?);
        let pca = Pca9685::init(
            bus.clone(),
            config.pwm.address,
            config.pwm.frequency,
            &mut Delay,
        )
        .map_err(|error| communication("pca9685", "initialise", &error))?;
        let attach = || Pca9685::attach(bus.clone(), config.pwm.address, config.pwm.frequency);
        let drivetrain = PcaDrivetrain::new(pca, config.motors, Arc::clone(&self.trip_flag))?;
        let pan = PcaServo::new(attach(), config.servos.pan, Arc::clone(&self.trip_flag))?;
        let tilt = PcaServo::new(attach(), config.servos.tilt, Arc::clone(&self.trip_flag))?;

        // 4. ADC.
        let adc = || {
            Ads7830::new(
                bus.clone(),
                config.analog.address,
                config.analog.max_read_attempts,
            )
        };
        let battery = AdcBattery::new(
            adc(),
            config.analog.battery,
            board.pcb_version.battery_scale(),
        );
        let light = AdcLightSensor::new(
            adc(),
            config.analog.left_light,
            config.analog.right_light,
            board.pcb_version.light_scale(),
        );

        // 5. GPIO.
        let chip = board.gpio_chip.as_path();
        let [left, center, right] = config.line.lines;
        let line = IrLineSensor::new(
            [
                CdevInput::request(chip, left)?,
                CdevInput::request(chip, center)?,
                CdevInput::request(chip, right)?,
            ],
            config.line.active_low,
            config.line.samples,
        );
        let distance = HcSr04::new(
            CdevEchoPins::request(
                chip,
                config.ultrasonic.trigger_line,
                config.ultrasonic.echo_line,
            )?,
            config.ultrasonic.timing,
            Arc::clone(&self.clock),
        );
        let buzzer: Option<Box<dyn Buzzer>> = if config.buzzer.enabled {
            // Requested at the silent level.
            let silent = !config.buzzer.active_high;
            let pin = CdevOutput::request(chip, config.buzzer.line, silent)?;
            Some(Box::new(GpioBuzzer::new(pin, config.buzzer.active_high)))
        } else {
            None
        };

        // 6. LEDs.
        let leds: Option<Box<dyn LedStrip>> = if config.leds.enabled {
            let spi = open_spi(&board.spi_device, config.leds.spi_speed_hz)?;
            Some(Box::new(SpiWs2812::new(
                spi,
                config.leds.count,
                config.leds.order,
            )))
        } else {
            None
        };

        // 7. Emergency stop on its own descriptor: no lock shared with `bus`.
        let emergency = PcaEmergencyStop::new(Pca9685::attach(
            open_i2c(&board.i2c_bus)?,
            config.pwm.address,
            config.pwm.frequency,
        ));

        // 8. Camera.
        let camera: Option<Arc<dyn Camera>> = config.camera.enabled.then(|| {
            Arc::new(RpicamCamera::new(
                config.camera.clone(),
                Arc::clone(&self.clock),
            )) as Arc<dyn Camera>
        });

        tracing::info!(pcb = ?board.pcb_version, "hardware adapters ready");
        Ok(HardwarePorts {
            rover: RoverPorts {
                drivetrain: Box::new(drivetrain),
                pan: Box::new(pan),
                tilt: Box::new(tilt),
                distance: Box::new(distance),
                line: Box::new(line),
                light: Box::new(light),
                battery: Box::new(battery),
                emergency: Arc::new(emergency),
                clock: Arc::clone(&self.clock),
            },
            indicators: IndicatorPorts { buzzer, leds },
            camera,
        })
    }
}

/// Opens an I²C character device.
fn open_i2c(path: &Path) -> Result<I2cdev, BuildError> {
    I2cdev::new(path).map_err(|error| BuildError::Open {
        path: path.to_path_buf(),
        cause: Box::new(error),
    })
}

/// Opens and configures the SPI device of the LED strip (mode 0, 8 bits).
fn open_spi(path: &Path, speed_hz: u32) -> Result<SpidevDevice, BuildError> {
    let open_error = |cause: Box<dyn std::error::Error + Send + Sync>| BuildError::Open {
        path: path.to_path_buf(),
        cause,
    };
    let mut spi = SpidevDevice::open(path).map_err(|e| open_error(Box::new(e)))?;
    let options = SpidevOptions::new()
        .bits_per_word(8)
        .max_speed_hz(speed_hz)
        .mode(SpiModeFlags::SPI_MODE_0)
        .build();
    spi.configure(&options)
        .map_err(|e| open_error(Box::new(e)))?;
    Ok(spi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analog::PcbVersion;

    #[test]
    fn invalid_configuration_is_rejected_before_any_device_access() {
        let mut config = HardwareConfig::freenove(PcbVersion::V2);
        config.buzzer.line = config.line.lines[0];
        let result = HardwareBuilder::new(config, Arc::new(TripFlag::new())).build();
        assert!(matches!(result, Err(BuildError::Config(_))));
    }

    #[test]
    fn missing_bus_is_reported_with_its_path() {
        let mut config = HardwareConfig::freenove(PcbVersion::V1);
        config.board.i2c_bus = "/nonexistent/i2c-42".into();
        let result = HardwareBuilder::new(config, Arc::new(TripFlag::new()))
            .clock(Arc::new(MonotonicClock::new()))
            .build();
        match result {
            Err(BuildError::Open { path, .. }) => {
                assert_eq!(path, Path::new("/nonexistent/i2c-42"));
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }
}
