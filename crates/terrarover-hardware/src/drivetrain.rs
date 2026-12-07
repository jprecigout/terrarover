//! [`Drivetrain`] adapter on the PCA9685: four DC motors, two channels each.
//!
//! H-bridge convention (`docs/materiel.md` § 4.2, ADR 0010):
//!
//! | Order | "forward" channel | "backward" channel |
//! |---|---|---|
//! | forward, duty `d > 0` | `d` | 0 |
//! | backward, duty `d < 0` | 0 | `|d|` |
//! | zero speed: **brake** | 4095 | 4095 |
//! | coast (free-wheel) | 0 | 0 |
//!
//! Safety rules (ADR 0011):
//! - the [`TripFlag`] is read right before every transaction and the write is
//!   refused with [`PortError::Unavailable`] while it is raised;
//! - only channels whose value changed are written (register cache); the cache
//!   is invalidated when the trip counter changed since the last write (someone
//!   else cut the outputs) and after any failed write (register state unknown);
//! - dropping the adapter sets every motor channel to 0 (RAII).

use std::sync::Arc;

use embedded_hal::i2c::I2c;
use terrarover_core::ports::{Drivetrain, PortError, WheelSpeeds};
use terrarover_core::safety::TripFlag;
use terrarover_core::units::Speed;

use crate::chips::{Pca9685, PwmChannel, Ticks};
use crate::error::{ConfigError, communication};

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "pca9685-motors";

/// Signed PCA9685 duty of one motor, in `-4095..=4095` (sign = direction).
///
/// Newtype pattern: the only place where the domain [`Speed`] ratio becomes a
/// register value (ADR 0010).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Duty(i16);

impl Duty {
    /// Largest magnitude (12-bit full scale).
    pub const MAX: i16 = 4095;

    /// Converts a power ratio: `round(ratio × 4095)`.
    #[must_use]
    pub fn from_speed(speed: Speed) -> Self {
        // `Speed` is within [-1, 1], so the product is within ±4095 and the
        // cast cannot truncate.
        Self((speed.ratio() * f32::from(Self::MAX)).round() as i16)
    }

    /// Signed duty value.
    #[must_use]
    pub const fn get(self) -> i16 {
        self.0
    }

    /// Values of the (forward, backward) channels for this duty.
    ///
    /// A duty that rounds to 0 brakes, like a zero [`Speed`]: zero power always
    /// means "brake", never "free-wheel" (ADR 0010).
    #[must_use]
    pub fn channel_values(self) -> (Ticks, Ticks) {
        let magnitude = Ticks::saturating(self.0.unsigned_abs());
        match self.0 {
            0 => (Ticks::MAX, Ticks::MAX),
            d if d > 0 => (magnitude, Ticks::ZERO),
            _ => (Ticks::ZERO, magnitude),
        }
    }
}

impl TryFrom<i16> for Duty {
    type Error = crate::chips::RangeError;

    fn try_from(value: i16) -> Result<Self, Self::Error> {
        if value.unsigned_abs() <= Self::MAX.unsigned_abs() {
            Ok(Self(value))
        } else {
            Err(crate::chips::RangeError {
                kind: "motor duty magnitude",
                value: u32::from(value.unsigned_abs()),
                min: 0,
                max: 4095,
            })
        }
    }
}

/// The two PCA9685 channels driving one H-bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct MotorChannels {
    /// Channel driven to make the wheel turn forward.
    pub forward: PwmChannel,
    /// Channel driven to make the wheel turn backward.
    pub backward: PwmChannel,
}

impl MotorChannels {
    const fn new(forward: u8, backward: u8) -> Self {
        Self {
            forward: PwmChannel::new_const(forward),
            backward: PwmChannel::new_const(backward),
        }
    }
}

/// Channel assignment of the four motors.
///
/// The default is the Freenove mapping (`docs/materiel.md` § 4.2), still to be
/// confirmed wheel by wheel with the wheels lifted: swap `forward` and
/// `backward` in the configuration if a wheel turns the wrong way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct MotorChannelMap {
    /// Front-left wheel (Freenove `left_upper_wheel`).
    pub front_left: MotorChannels,
    /// Rear-left wheel (Freenove `left_lower_wheel`).
    pub rear_left: MotorChannels,
    /// Front-right wheel (Freenove `right_upper_wheel`).
    pub front_right: MotorChannels,
    /// Rear-right wheel (Freenove `right_lower_wheel`).
    pub rear_right: MotorChannels,
}

impl Default for MotorChannelMap {
    fn default() -> Self {
        Self {
            front_left: MotorChannels::new(1, 0),
            rear_left: MotorChannels::new(2, 3),
            front_right: MotorChannels::new(7, 6),
            rear_right: MotorChannels::new(5, 4),
        }
    }
}

impl MotorChannelMap {
    /// Wheels in the [`WheelSpeeds::to_array`] order (FL, RL, FR, RR).
    #[must_use]
    pub const fn wheels(&self) -> [MotorChannels; 4] {
        [
            self.front_left,
            self.rear_left,
            self.front_right,
            self.rear_right,
        ]
    }

    /// Every channel used by the motors.
    #[must_use]
    pub fn channels(&self) -> [PwmChannel; 8] {
        let w = self.wheels();
        [
            w[0].forward,
            w[0].backward,
            w[1].forward,
            w[1].backward,
            w[2].forward,
            w[2].backward,
            w[3].forward,
            w[3].backward,
        ]
    }

    /// Checks that the eight channels are distinct.
    ///
    /// # Errors
    /// [`ConfigError::DuplicatePwmChannel`] naming the first repeated channel.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut seen = [false; PwmChannel::COUNT];
        for channel in self.channels() {
            if std::mem::replace(&mut seen[channel.index()], true) {
                return Err(ConfigError::DuplicatePwmChannel(channel.into()));
            }
        }
        Ok(())
    }
}

/// Per-channel value, `None` when not a motor channel or unknown.
type ChannelValues = [Option<Ticks>; PwmChannel::COUNT];

/// [`Drivetrain`] on a PCA9685.
///
/// Adapter pattern (domain [`WheelSpeeds`] → PCA9685 registers) and RAII
/// (`Drop` sets the motor channels to 0 without ever panicking).
#[derive(Debug)]
pub struct PcaDrivetrain<I2C: I2c> {
    pca: Pca9685<I2C>,
    map: MotorChannelMap,
    trip_flag: Arc<TripFlag>,
    /// Last values known to be in the chip registers.
    cache: ChannelValues,
    /// Trip counter observed at the last write attempt.
    seen_trips: u64,
}

impl<I2C: I2c> PcaDrivetrain<I2C> {
    /// Creates the adapter. The chip must already be configured
    /// ([`Pca9685::init`]); nothing is written until the first order, and the
    /// first order writes every motor channel (empty cache).
    ///
    /// # Errors
    /// [`ConfigError`] if `map` uses a channel twice.
    pub fn new(
        pca: Pca9685<I2C>,
        map: MotorChannelMap,
        trip_flag: Arc<TripFlag>,
    ) -> Result<Self, ConfigError> {
        map.validate()?;
        let seen_trips = trip_flag.trip_count();
        Ok(Self {
            pca,
            map,
            trip_flag,
            cache: [None; PwmChannel::COUNT],
            seen_trips,
        })
    }

    /// Writes the (forward, backward) values of the four wheels, in
    /// [`WheelSpeeds::to_array`] order, honouring the trip flag and the cache.
    fn apply(&mut self, outputs: [(Ticks, Ticks); 4]) -> Result<(), PortError> {
        // Checked right before the transaction: once the supervisor has raised
        // the flag, no new write may clear the cut-off bits (ADR 0011).
        if self.trip_flag.is_raised() {
            return Err(PortError::Unavailable { device: DEVICE });
        }
        let trips = self.trip_flag.trip_count();
        if trips != self.seen_trips {
            // An emergency cut-off happened since our last write: the
            // registers no longer hold what the cache says.
            self.cache = [None; PwmChannel::COUNT];
            self.seen_trips = trips;
        }

        let mut desired: ChannelValues = [None; PwmChannel::COUNT];
        for (wheel, (forward, backward)) in self.map.wheels().into_iter().zip(outputs) {
            desired[wheel.forward.index()] = Some(forward);
            desired[wheel.backward.index()] = Some(backward);
        }

        for &(start, end) in changed_spans(&desired, &self.cache).as_slice() {
            if let Err(error) = write_span(&mut self.pca, &desired, start, end) {
                // Unknown register state after a failed transaction: force a
                // full rewrite next time.
                self.cache = [None; PwmChannel::COUNT];
                return Err(communication(DEVICE, "write motor channels", &error));
            }
            self.cache[start..=end].copy_from_slice(&desired[start..=end]);
        }
        Ok(())
    }
}

/// Spans `(first, last)` of channels to write, stored inline: the control
/// cycle must not allocate (`docs/architecture.md` § 10). Eight motor channels
/// form at most eight runs.
#[derive(Debug, Clone, Copy, Default)]
struct Spans {
    items: [(usize, usize); 8],
    len: usize,
}

impl Spans {
    fn push(&mut self, span: (usize, usize)) {
        // At most one span per run and at most 8 runs (one per motor channel);
        // the bound is checked anyway rather than trusted.
        if let Some(slot) = self.items.get_mut(self.len) {
            *slot = span;
            self.len += 1;
        }
    }

    fn as_slice(&self) -> &[(usize, usize)] {
        &self.items[..self.len]
    }
}

/// Spans of channels to write.
///
/// Motor channels are grouped into runs of consecutive channel numbers; in
/// each run, the span goes from the first to the last changed channel. An
/// unchanged channel inside a span is rewritten with the same value, which is
/// harmless and cheaper than an extra I²C transaction (with the default map,
/// channels 0–7 form one run: at most one transaction per order).
fn changed_spans(desired: &ChannelValues, cache: &ChannelValues) -> Spans {
    let mut spans = Spans::default();
    let mut channel = 0;
    while channel < PwmChannel::COUNT {
        if desired[channel].is_none() {
            channel += 1;
            continue;
        }
        let mut first_changed = None;
        let mut last_changed = None;
        while channel < PwmChannel::COUNT && desired[channel].is_some() {
            if desired[channel] != cache[channel] {
                first_changed.get_or_insert(channel);
                last_changed = Some(channel);
            }
            channel += 1;
        }
        if let (Some(first), Some(last)) = (first_changed, last_changed) {
            spans.push((first, last));
        }
    }
    spans
}

/// Writes `desired[start..=end]` in one transaction; every entry of the span
/// is a motor channel (guaranteed by [`changed_spans`]).
fn write_span<I2C: I2c>(
    pca: &mut Pca9685<I2C>,
    desired: &ChannelValues,
    start: usize,
    end: usize,
) -> Result<(), I2C::Error> {
    let mut values = [Ticks::ZERO; PwmChannel::COUNT];
    for (slot, value) in values.iter_mut().zip(&desired[start..=end]) {
        *slot = value.unwrap_or(Ticks::ZERO);
    }
    // `start` < 16 because it indexes a 16-entry array.
    let first = PwmChannel::try_from(start as u8).unwrap_or(PwmChannel::new_const(0));
    pca.set_channels(first, &values[..=end - start])
}

impl<I2C: I2c + Send> Drivetrain for PcaDrivetrain<I2C> {
    fn set_wheels(&mut self, speeds: WheelSpeeds) -> Result<(), PortError> {
        self.apply(
            speeds
                .to_array()
                .map(|speed| Duty::from_speed(speed).channel_values()),
        )
    }

    fn brake(&mut self) -> Result<(), PortError> {
        self.apply([(Ticks::MAX, Ticks::MAX); 4])
    }

    fn coast(&mut self) -> Result<(), PortError> {
        self.apply([(Ticks::ZERO, Ticks::ZERO); 4])
    }
}

impl<I2C: I2c> Drop for PcaDrivetrain<I2C> {
    /// Last safety net (ADR 0007, layer 5): every motor channel to 0.
    ///
    /// The trip flag and the cache are ignored on purpose: writing 0 can never
    /// power a motor, and the cache may be stale. Errors are logged, never
    /// propagated, and nothing here can panic.
    fn drop(&mut self) {
        let mut zeros: ChannelValues = [None; PwmChannel::COUNT];
        for channel in self.map.channels() {
            zeros[channel.index()] = Some(Ticks::ZERO);
        }
        let unknown: ChannelValues = [None; PwmChannel::COUNT];
        for &(start, end) in changed_spans(&zeros, &unknown).as_slice() {
            if let Err(error) = write_span(&mut self.pca, &zeros, start, end) {
                tracing::warn!(?error, "could not zero the motor channels on drop");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips::{I2cAddress, PwmFrequency};
    use embedded_hal::i2c::ErrorKind;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    const ADDR: u8 = 0x40;

    fn speed(ratio: f32) -> Speed {
        Speed::try_from(ratio).unwrap()
    }

    /// Bytes of a channel run starting at `first` with `ticks` values.
    fn run(first: u8, ticks: &[u16]) -> Transaction {
        let mut bytes = vec![0x06 + 4 * first];
        for t in ticks {
            bytes.extend_from_slice(&[0, 0, (t & 0xFF) as u8, (t >> 8) as u8]);
        }
        Transaction::write(ADDR, bytes)
    }

    /// Write performed by `Drop` with the default map.
    fn drop_write() -> Transaction {
        run(0, &[0; 8])
    }

    fn drivetrain(i2c: &Mock, flag: &Arc<TripFlag>) -> PcaDrivetrain<Mock> {
        let pca = Pca9685::attach(
            i2c.clone(),
            I2cAddress::new_const(ADDR),
            PwmFrequency::SERVO_50_HZ,
        );
        PcaDrivetrain::new(pca, MotorChannelMap::default(), Arc::clone(flag)).unwrap()
    }

    #[test]
    fn duty_conversion_and_channel_values() {
        assert_eq!(Duty::from_speed(Speed::FULL_FORWARD).get(), 4095);
        assert_eq!(Duty::from_speed(Speed::FULL_BACKWARD).get(), -4095);
        assert_eq!(Duty::from_speed(speed(0.5)).get(), 2048);
        assert_eq!(
            Duty::from_speed(Speed::ZERO).channel_values(),
            (Ticks::MAX, Ticks::MAX)
        );
        // A ratio that rounds to a zero duty brakes too.
        assert_eq!(
            Duty::from_speed(speed(0.0001)).channel_values(),
            (Ticks::MAX, Ticks::MAX)
        );
        assert_eq!(
            Duty::try_from(-100).unwrap().channel_values(),
            (Ticks::ZERO, Ticks::saturating(100))
        );
        assert!(Duty::try_from(4096).is_err());
        assert!(Duty::try_from(i16::MIN).is_err());
    }

    #[test]
    fn default_map_matches_materiel_md_and_rejects_duplicates() {
        let channels: Vec<u8> = MotorChannelMap::default()
            .channels()
            .iter()
            .map(|c| u8::from(*c))
            .collect();
        assert_eq!(channels, [1, 0, 2, 3, 7, 6, 5, 4]);
        let mut map = MotorChannelMap::default();
        map.rear_right.forward = PwmChannel::new_const(1);
        assert_eq!(map.validate(), Err(ConfigError::DuplicatePwmChannel(1)));
    }

    #[test]
    fn first_order_writes_all_channels_in_one_transaction() {
        let flag = Arc::new(TripFlag::new());
        // FL forward full (ch1 = 4095, ch0 = 0), RL backward full (ch2 = 0,
        // ch3 = 4095), FR zero = brake (ch7 = ch6 = 4095), RR half forward
        // (ch5 = 2048, ch4 = 0).
        let mut i2c = Mock::new(&[
            run(0, &[0, 4095, 0, 4095, 0, 2048, 4095, 4095]),
            drop_write(),
        ]);
        let mut dt = drivetrain(&i2c, &flag);
        let speeds = WheelSpeeds::from_array([
            Speed::FULL_FORWARD,
            Speed::FULL_BACKWARD,
            Speed::ZERO,
            speed(0.5),
        ]);
        dt.set_wheels(speeds).unwrap();
        drop(dt);
        i2c.done();
    }

    #[test]
    fn unchanged_channels_are_not_rewritten() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[
            run(0, &[4095; 8]),
            // Front-right from brake to full forward: channel 7 stays at
            // 4095, only channel 6 (backward) drops to 0.
            run(6, &[0]),
            drop_write(),
        ]);
        let mut dt = drivetrain(&i2c, &flag);
        dt.brake().unwrap();
        dt.brake().unwrap();
        dt.set_wheels(WheelSpeeds::STOPPED).unwrap();
        let mut speeds = WheelSpeeds::STOPPED;
        speeds.front_right = Speed::FULL_FORWARD;
        dt.set_wheels(speeds).unwrap();
        drop(dt);
        i2c.done();
    }

    #[test]
    fn raised_trip_flag_refuses_writes_then_invalidates_cache() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[
            run(0, &[4095; 8]),
            // After the trip, the identical order is written again in full.
            run(0, &[4095; 8]),
            drop_write(),
        ]);
        let mut dt = drivetrain(&i2c, &flag);
        dt.brake().unwrap();
        flag.raise();
        assert!(matches!(
            dt.brake(),
            Err(PortError::Unavailable {
                device: "pca9685-motors"
            })
        ));
        assert!(dt.coast().is_err());
        flag.clear();
        dt.brake().unwrap();
        drop(dt);
        i2c.done();
    }

    #[test]
    fn failed_write_invalidates_cache() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[
            run(0, &[0; 8]).with_error(ErrorKind::Other),
            run(0, &[0; 8]),
            drop_write(),
        ]);
        let mut dt = drivetrain(&i2c, &flag);
        let error = dt.coast().unwrap_err();
        assert!(matches!(error, PortError::Communication { .. }));
        dt.coast().unwrap();
        drop(dt);
        i2c.done();
    }

    #[test]
    fn split_runs_with_custom_map() {
        let flag = Arc::new(TripFlag::new());
        // Motors on channels 0-3 and 12-15: two runs, two transactions.
        let map = MotorChannelMap {
            front_left: MotorChannels::new(0, 1),
            rear_left: MotorChannels::new(2, 3),
            front_right: MotorChannels::new(12, 13),
            rear_right: MotorChannels::new(14, 15),
        };
        let mut i2c = Mock::new(&[
            run(0, &[0; 4]),
            run(12, &[0; 4]),
            run(0, &[0; 4]),
            run(12, &[0; 4]),
        ]);
        let pca = Pca9685::attach(
            i2c.clone(),
            I2cAddress::new_const(ADDR),
            PwmFrequency::SERVO_50_HZ,
        );
        let mut dt = PcaDrivetrain::new(pca, map, flag).unwrap();
        dt.coast().unwrap();
        drop(dt);
        i2c.done();
    }

    #[test]
    fn drop_error_is_swallowed() {
        let flag = Arc::new(TripFlag::new());
        let mut i2c = Mock::new(&[drop_write().with_error(ErrorKind::Other)]);
        drop(drivetrain(&i2c, &flag));
        i2c.done();
    }
}
