//! Driven ports: the hardware-agnostic interfaces the domain depends on.
//!
//! Ports & Adapters pattern (hexagonal architecture, ADR 0001): the core only
//! sees these traits; `terrarover-hardware` and `terrarover-sim` implement
//! them. Every port returns [`PortError`] (ADR 0008) and is object-safe so it
//! can be injected as `Box<dyn Port>` or `Arc<dyn Port>`.

mod actuators;
mod camera;
mod clock;
mod sensors;

use std::{error::Error, time::Duration};

pub use actuators::{Buzzer, Drivetrain, EmergencyStop, LedStrip, Servo, WheelSpeeds};
pub use camera::{Camera, CameraSettings, Frame, PixelFormat};
pub use clock::{Clock, MonotonicClock};
pub use sensors::{
    BatteryMonitor, DistanceSensor, LightReading, LightSensor, LineReading, LineSensor,
};

/// Boxed underlying cause of a [`PortError`].
pub type BoxedCause = Box<dyn Error + Send + Sync + 'static>;

/// Error reported by any driven port.
///
/// Adapters map their own errors (I²C, GPIO, SPI, process) into one of these
/// variants and keep the original error as the `source()`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortError {
    /// Communication with the device failed (bus error, NACK, I/O error).
    #[error("communication with {device} failed")]
    Communication {
        /// Human-readable device name, e.g. `"pca9685"`.
        device: &'static str,
        /// Underlying cause.
        #[source]
        cause: BoxedCause,
    },
    /// The device did not answer in time.
    #[error("{device} did not answer within {timeout:?}")]
    Timeout {
        /// Human-readable device name.
        device: &'static str,
        /// Time waited before giving up.
        timeout: Duration,
    },
    /// The device returned inconsistent data (e.g. unstable ADC readings).
    #[error("{device} returned invalid data: {reason}")]
    InvalidData {
        /// Human-readable device name.
        device: &'static str,
        /// Short explanation.
        reason: &'static str,
    },
    /// The device is not available (not started, already released, process exited,
    /// or writes refused because the loop watchdog tripped).
    #[error("{device} is unavailable")]
    Unavailable {
        /// Human-readable device name.
        device: &'static str,
    },
}

impl PortError {
    /// Returns the name of the device that reported the error.
    #[must_use]
    pub fn device(&self) -> &'static str {
        match self {
            Self::Communication { device, .. }
            | Self::Timeout { device, .. }
            | Self::InvalidData { device, .. }
            | Self::Unavailable { device } => device,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_error_keeps_source_and_device() {
        let cause = std::io::Error::other("nack");
        let err = PortError::Communication {
            device: "pca9685",
            cause: Box::new(cause),
        };
        assert_eq!(err.device(), "pca9685");
        assert_eq!(err.to_string(), "communication with pca9685 failed");
        assert_eq!(
            err.source().map(ToString::to_string).as_deref(),
            Some("nack")
        );
    }

    #[test]
    fn ports_are_object_safe() {
        // Compile-time check (ADR 0008): every port can be boxed.
        fn boxed<T: ?Sized>(_: Option<Box<T>>) {}
        fn shared<T: ?Sized>(_: Option<std::sync::Arc<T>>) {}
        boxed::<dyn Drivetrain>(None);
        boxed::<dyn Servo>(None);
        boxed::<dyn Buzzer>(None);
        boxed::<dyn LedStrip>(None);
        boxed::<dyn DistanceSensor>(None);
        boxed::<dyn LineSensor>(None);
        boxed::<dyn LightSensor>(None);
        boxed::<dyn BatteryMonitor>(None);
        shared::<dyn EmergencyStop>(None);
        shared::<dyn Camera>(None);
        shared::<dyn Clock>(None);
    }
}
