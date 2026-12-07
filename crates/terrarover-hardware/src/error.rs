//! Errors of the hardware crate and their mapping to the core [`PortError`].
//!
//! `embedded-hal` bus errors only implement `Debug` (not `std::error::Error`),
//! so they are captured as text in a [`BusFault`] before being boxed as the
//! `source()` of a [`PortError::Communication`] (ADR 0008: adapters keep the
//! original cause).

use std::fmt::Debug;
#[cfg(feature = "linux")]
use std::path::PathBuf;

use terrarover_core::ports::PortError;

use crate::chips::RangeError;

/// Failure of an `embedded-hal` bus operation, kept as the cause of a
/// [`PortError::Communication`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{operation} failed: {detail}")]
pub struct BusFault {
    /// What was being done, e.g. `"write motor channels"`.
    pub operation: &'static str,
    /// `Debug` rendering of the bus error.
    pub detail: String,
}

impl BusFault {
    /// Captures `error` while performing `operation`.
    pub fn new(operation: &'static str, error: &impl Debug) -> Self {
        Self {
            operation,
            detail: format!("{error:?}"),
        }
    }
}

/// Builds a [`PortError::Communication`] for `device` from a bus error.
pub(crate) fn communication(
    device: &'static str,
    operation: &'static str,
    error: &impl Debug,
) -> PortError {
    PortError::Communication {
        device,
        cause: Box::new(BusFault::new(operation, error)),
    }
}

/// Builds a [`PortError::Communication`] for `device` from a standard error.
#[cfg(feature = "linux")]
pub(crate) fn io_failure(
    device: &'static str,
    error: impl std::error::Error + Send + Sync + 'static,
) -> PortError {
    PortError::Communication {
        device,
        cause: Box::new(error),
    }
}

/// Invalid [`crate::config::HardwareConfig`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// A value is outside its hardware range.
    #[error(transparent)]
    Range(#[from] RangeError),
    /// The same PWM channel is used twice (motors and servos share the chip).
    #[error("PWM channel {0} is assigned more than once")]
    DuplicatePwmChannel(u8),
    /// The same ADS7830 input is used twice.
    #[error("ADC channel {0} is assigned more than once")]
    DuplicateAdcChannel(u8),
    /// The same GPIO line is used twice.
    #[error("GPIO line {0} is assigned more than once")]
    DuplicateGpioLine(u32),
    /// A field has an unusable value.
    #[error("invalid {field}: {reason}")]
    Invalid {
        /// Configuration field, e.g. `"servos.pan.microseconds_per_degree"`.
        field: &'static str,
        /// Why it is rejected.
        reason: &'static str,
    },
}

/// Failure of [`crate::builder::HardwareBuilder::build`].
#[cfg(feature = "linux")]
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// The configuration is inconsistent.
    #[error("invalid hardware configuration")]
    Config(#[from] ConfigError),
    /// A device file could not be opened or configured.
    #[error("cannot open {path}")]
    Open {
        /// Device path, e.g. `/dev/i2c-1`.
        path: PathBuf,
        /// Underlying error.
        #[source]
        cause: terrarover_core::ports::BoxedCause,
    },
    /// A GPIO line is already claimed by another consumer (typically the
    /// serial console on GPIO14/15, `docs/materiel.md` § 6).
    #[error("GPIO line {line} of {chip} is already used by \"{consumer}\"")]
    LineBusy {
        /// GPIO chip path.
        chip: PathBuf,
        /// Line offset.
        line: u32,
        /// Current consumer reported by the kernel.
        consumer: String,
    },
    /// A device answered with an error during initialisation.
    #[error("hardware initialisation failed")]
    Port(#[from] PortError),
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    #[test]
    fn communication_error_keeps_bus_detail() {
        let err = communication("pca9685", "write", &embedded_hal::i2c::ErrorKind::Other);
        assert_eq!(err.device(), "pca9685");
        assert_eq!(
            err.source().map(ToString::to_string).as_deref(),
            Some("write failed: Other")
        );
    }
}
