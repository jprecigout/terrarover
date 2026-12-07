//! GPIO lines through the Linux character device (`gpiocdev`, uAPI v2, ADR 0004).
//!
//! - [`CdevInput`] / [`CdevOutput`] implement the `embedded-hal` digital
//!   traits, so that [`crate::line::IrLineSensor`] and
//!   [`crate::buzzer::GpioBuzzer`] stay generic and testable with mocks;
//! - [`CdevEchoPins`] implements [`EchoPins`] for the HC-SR04 with
//!   kernel-timestamped edge events;
//! - [`ensure_free`] refuses lines already claimed by another consumer, which
//!   catches the serial console on GPIO14/15 (`docs/materiel.md` § 6) with an
//!   explicit message instead of a bare `EBUSY`.
//!
//! Inputs are requested with a pull-down bias, like the `gpiozero` defaults
//! used by the Freenove code (`LineSensor` and `DistanceSensor` echo,
//! `pull_up=False`).
//!
//! Every requested line is released when its request is dropped (RAII).

use std::path::Path;
use std::time::Duration;

use embedded_hal::digital::{ErrorKind, ErrorType, InputPin, OutputPin};
use gpiocdev::Request;
use gpiocdev::chip::Chip;
use gpiocdev::line::{Bias, EdgeDetection, EdgeKind, Value};
use terrarover_core::ports::BoxedCause;

use crate::config::GpioLine;
use crate::error::BuildError;
use crate::ultrasonic::{EchoEdge, EchoPins};

/// Consumer label shown by `gpioinfo` for the lines held by TerraRover.
const CONSUMER: &str = "terrarover";

/// Most stale echo edges dropped before a measurement. A floating or noisy
/// line could otherwise keep the purge loop (and the control cycle) busy
/// forever; leftovers are skipped by the direction check of the measurement.
const MAX_DISCARDED_EDGES: usize = 64;

/// Error of a `gpiocdev` operation, usable as an `embedded-hal` digital error.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct GpioError(#[from] gpiocdev::Error);

impl embedded_hal::digital::Error for GpioError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// Maps a request failure to a [`BuildError::Open`] on `chip`.
fn open_error(chip: &Path, error: gpiocdev::Error) -> BuildError {
    BuildError::Open {
        path: chip.to_path_buf(),
        cause: Box::new(error),
    }
}

/// Fails if one of `lines` is already used (kernel driver, console, other
/// program).
///
/// # Errors
/// [`BuildError::Open`] if the chip cannot be read, [`BuildError::LineBusy`]
/// naming the current consumer otherwise.
pub fn ensure_free(chip: &Path, lines: &[GpioLine]) -> Result<(), BuildError> {
    let handle = Chip::from_path(chip).map_err(|e| open_error(chip, e))?;
    for line in lines {
        let info = handle
            .line_info(line.offset())
            .map_err(|e| open_error(chip, e))?;
        if info.used {
            return Err(BuildError::LineBusy {
                chip: chip.to_path_buf(),
                line: line.offset(),
                consumer: info.consumer,
            });
        }
    }
    Ok(())
}

/// One GPIO input.
#[derive(Debug)]
pub struct CdevInput {
    request: Request,
}

impl CdevInput {
    /// Requests `line` of `chip` as an input with a pull-down bias.
    ///
    /// # Errors
    /// [`BuildError`] if the line is busy or cannot be requested.
    pub fn request(chip: &Path, line: GpioLine) -> Result<Self, BuildError> {
        ensure_free(chip, &[line])?;
        let request = Request::builder()
            .on_chip(chip)
            .with_consumer(CONSUMER)
            .with_line(line.offset())
            .as_input()
            .with_bias(Bias::PullDown)
            .request()
            .map_err(|e| open_error(chip, e))?;
        Ok(Self { request })
    }
}

impl ErrorType for CdevInput {
    type Error = GpioError;
}

impl InputPin for CdevInput {
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(self.request.lone_value()? == Value::Active)
    }

    fn is_low(&mut self) -> Result<bool, Self::Error> {
        self.is_high().map(|high| !high)
    }
}

/// One GPIO output.
#[derive(Debug)]
pub struct CdevOutput {
    request: Request,
}

impl CdevOutput {
    /// Requests `line` of `chip` as an output, initially at `high`.
    ///
    /// # Errors
    /// [`BuildError`] if the line is busy or cannot be requested.
    pub fn request(chip: &Path, line: GpioLine, high: bool) -> Result<Self, BuildError> {
        ensure_free(chip, &[line])?;
        let request = Request::builder()
            .on_chip(chip)
            .with_consumer(CONSUMER)
            .with_line(line.offset())
            .as_output(level(high))
            .request()
            .map_err(|e| open_error(chip, e))?;
        Ok(Self { request })
    }
}

/// Raw level for a boolean "high".
fn level(high: bool) -> Value {
    if high { Value::Active } else { Value::Inactive }
}

impl ErrorType for CdevOutput {
    type Error = GpioError;
}

impl OutputPin for CdevOutput {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        Ok(self.request.set_lone_value(Value::Inactive)?)
    }

    fn set_high(&mut self) -> Result<(), Self::Error> {
        Ok(self.request.set_lone_value(Value::Active)?)
    }
}

/// Trigger and echo lines of an HC-SR04.
#[derive(Debug)]
pub struct CdevEchoPins {
    trigger: Request,
    echo: Request,
}

impl CdevEchoPins {
    /// Requests `trigger` as an output (low) and `echo` as an input reporting
    /// both edges, timestamped with `CLOCK_MONOTONIC` by the kernel.
    ///
    /// # Errors
    /// [`BuildError`] if a line is busy or cannot be requested.
    pub fn request(chip: &Path, trigger: GpioLine, echo: GpioLine) -> Result<Self, BuildError> {
        ensure_free(chip, &[trigger, echo])?;
        let trigger = Request::builder()
            .on_chip(chip)
            .with_consumer(CONSUMER)
            .with_line(trigger.offset())
            .as_output(Value::Inactive)
            .request()
            .map_err(|e| open_error(chip, e))?;
        let echo = Request::builder()
            .on_chip(chip)
            .with_consumer(CONSUMER)
            .with_line(echo.offset())
            .as_input()
            .with_bias(Bias::PullDown)
            .with_edge_detection(EdgeDetection::BothEdges)
            .request()
            .map_err(|e| open_error(chip, e))?;
        Ok(Self { trigger, echo })
    }
}

impl EchoPins for CdevEchoPins {
    fn discard_pending_edges(&mut self) -> Result<(), BoxedCause> {
        for _ in 0..MAX_DISCARDED_EDGES {
            if !self.echo.has_edge_event()? {
                break;
            }
            self.echo.read_edge_event()?;
        }
        Ok(())
    }

    fn trigger(&mut self, pulse: Duration) -> Result<(), BoxedCause> {
        self.trigger.set_lone_value(Value::Active)?;
        // `sleep` lasts at least `pulse` (usually ~60–100 µs on Linux), which
        // satisfies the ≥ 10 µs requirement; a longer pulse is harmless.
        std::thread::sleep(pulse);
        self.trigger.set_lone_value(Value::Inactive)?;
        Ok(())
    }

    fn wait_edge(&mut self, timeout: Duration) -> Result<Option<EchoEdge>, BoxedCause> {
        if !self.echo.wait_edge_event(timeout)? {
            return Ok(None);
        }
        let event = self.echo.read_edge_event()?;
        Ok(Some(EchoEdge {
            rising: event.kind == EdgeKind::Rising,
            timestamp: Duration::from_nanos(event.timestamp_ns),
        }))
    }
}
