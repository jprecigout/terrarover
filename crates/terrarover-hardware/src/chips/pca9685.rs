//! Generic driver of the NXP PCA9685 16-channel, 12-bit PWM controller.
//!
//! Register map and constants come from `docs/materiel.md` § 4.1. The driver
//! always uses the `ON = 0, OFF = n` encoding: each output goes high at the
//! start of the period and low after `n` ticks of 1/4096 period, like the
//! Freenove reference.
//!
//! Evaluation of the `pwm-pca9685` crate (ADR 0004, point 1): it supports
//! embedded-hal 1.x, but a home-made driver was kept because the adapters need
//! exact control of the bytes on the wire (contiguous multi-channel write of
//! only the changed motor channels, `ALL_LED_OFF_H` cut-off from a second
//! handle that must not reconfigure the chip) and byte-level tests against
//! `materiel.md`; the driver is about a hundred lines.

use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;

use super::{I2cAddress, PulseWidth, PwmChannel, PwmFrequency, Ticks};

/// `MODE1` register.
pub const MODE1: u8 = 0x00;
/// `PRESCALE` register (writable only while the oscillator sleeps).
pub const PRESCALE: u8 = 0xFE;
/// `LED0_ON_L`, first register of channel 0; each channel uses 4 registers.
pub const LED0_ON_L: u8 = 0x06;
/// `ALL_LED_OFF_H`: bit 4 forces every output fully off.
pub const ALL_LED_OFF_H: u8 = 0xFD;

/// `MODE1` bit 7: restart the PWM channels after a sleep.
const MODE1_RESTART: u8 = 0x80;
/// `MODE1` bit 5: register auto-increment, required for multi-byte writes.
const MODE1_AUTO_INCREMENT: u8 = 0x20;
/// `MODE1` bit 4: low-power mode, oscillator off (needed to change the prescaler).
const MODE1_SLEEP: u8 = 0x10;
/// `LEDn_OFF_H` / `ALL_LED_OFF_H` bit 4: output fully off, overrides everything else.
const FULL_OFF: u8 = 0x10;

/// Internal oscillator frequency, in hertz.
const OSCILLATOR_HZ: u32 = 25_000_000;
/// Number of ticks in one PWM period (12-bit counter).
const TICKS_PER_PERIOD: u32 = 4096;
/// Oscillator start-up time after leaving sleep mode (datasheet: 500 µs max).
const OSCILLATOR_STARTUP_US: u32 = 500;

/// Prescaler value for `frequency`: `round(25 MHz / (4096 × f)) − 1`.
///
/// Integer form of the Freenove computation (`floor(x − 1 + 0.5)`), which gives
/// 121 for 50 Hz (`docs/materiel.md` § 4.1). Adding half the divisor before the
/// division performs the rounding without floating point.
#[must_use]
pub fn prescale_for(frequency: PwmFrequency) -> u8 {
    let divisor = TICKS_PER_PERIOD * u32::from(frequency.hertz());
    let rounded = (OSCILLATOR_HZ + divisor / 2) / divisor;
    // `PwmFrequency` is limited to 24..=1526 Hz, which maps to 253..=3
    // (3 is the datasheet minimum): the subtraction cannot underflow and the
    // value fits in a byte.
    u8::try_from(rounded.saturating_sub(1)).unwrap_or(u8::MAX)
}

/// Handle on one PCA9685 at a given address.
///
/// Several handles may target the same chip through a shared bus (motors,
/// each servo, emergency stop): only one of them is created with
/// [`Pca9685::init`], the others with [`Pca9685::attach`].
#[derive(Debug)]
pub struct Pca9685<I2C> {
    i2c: I2C,
    address: I2cAddress,
    frequency: PwmFrequency,
}

impl<I2C: I2c> Pca9685<I2C> {
    /// Takes a safe state and configures the chip for `frequency`.
    ///
    /// Sequence (each step is one I²C write):
    /// 1. `ALL_LED_OFF_H = 0x10`: every output off first, because the chip
    ///    keeps the outputs of a previous run (crash, watchdog reboot) and
    ///    nothing must move while it is reconfigured;
    /// 2. `MODE1 = SLEEP | AI`: the prescaler can only be written while asleep;
    /// 3. `PRESCALE = prescale_for(frequency)`;
    /// 4. `MODE1 = AI`: wake up, auto-increment on (needed by
    ///    [`Pca9685::set_channels`]), `ALLCALL` off as in the Freenove code;
    /// 5. wait 500 µs for the oscillator;
    /// 6. `MODE1 = RESTART | AI`, as the Freenove code does after a sleep.
    ///
    /// The outputs stay off (step 1) until a channel is written.
    ///
    /// # Errors
    /// Returns the bus error of the first failed write.
    pub fn init(
        i2c: I2C,
        address: I2cAddress,
        frequency: PwmFrequency,
        delay: &mut impl DelayNs,
    ) -> Result<Self, I2C::Error> {
        let mut chip = Self::attach(i2c, address, frequency);
        chip.all_off()?;
        chip.write_register(MODE1, MODE1_SLEEP | MODE1_AUTO_INCREMENT)?;
        chip.write_register(PRESCALE, prescale_for(frequency))?;
        chip.write_register(MODE1, MODE1_AUTO_INCREMENT)?;
        delay.delay_us(OSCILLATOR_STARTUP_US);
        chip.write_register(MODE1, MODE1_RESTART | MODE1_AUTO_INCREMENT)?;
        Ok(chip)
    }

    /// Wraps an already configured chip without any bus access.
    ///
    /// Used for secondary handles (servos, emergency stop) once
    /// [`Pca9685::init`] has run; `frequency` must be the configured one, it
    /// is only used to convert pulse widths.
    #[must_use]
    pub fn attach(i2c: I2C, address: I2cAddress, frequency: PwmFrequency) -> Self {
        Self {
            i2c,
            address,
            frequency,
        }
    }

    /// PWM frequency this handle converts pulse widths with.
    #[must_use]
    pub fn frequency(&self) -> PwmFrequency {
        self.frequency
    }

    /// Sets one output to be high during `ticks` out of every 4096.
    ///
    /// Writing a channel clears its "full off" bit, including one set by
    /// [`Pca9685::all_off`] (see ADR 0011 for the consequences).
    ///
    /// # Errors
    /// Returns the bus error.
    pub fn set_channel(&mut self, channel: PwmChannel, ticks: Ticks) -> Result<(), I2C::Error> {
        self.set_channels(channel, &[ticks])
    }

    /// Writes consecutive channels `first, first + 1, …` in one auto-incremented
    /// I²C transaction (`1 + 4 × n` bytes).
    ///
    /// # Errors
    /// Returns the bus error.
    ///
    /// # Panics
    /// Panics if the run goes past channel 15; callers build runs from valid
    /// [`PwmChannel`] values, so this is a programming error.
    pub fn set_channels(&mut self, first: PwmChannel, ticks: &[Ticks]) -> Result<(), I2C::Error> {
        assert!(
            first.index() + ticks.len() <= PwmChannel::COUNT,
            "PCA9685 channel run past channel 15"
        );
        // Register address + 4 bytes per channel; 16 channels at most.
        let mut buffer = [0_u8; 1 + 4 * PwmChannel::COUNT];
        let length = 1 + 4 * ticks.len();
        // Channel registers are 4 apart starting at LED0_ON_L; index <= 15 so
        // the result is at most 0x42 and fits in a byte.
        buffer[0] = LED0_ON_L + 4 * first.0;
        for (slot, value) in buffer[1..length].chunks_exact_mut(4).zip(ticks) {
            let [off_low, off_high] = value.get().to_le_bytes();
            // ON = 0 (rising edge at the start of the period), OFF = ticks.
            slot.copy_from_slice(&[0x00, 0x00, off_low, off_high]);
        }
        self.i2c.write(self.address.get(), &buffer[..length])
    }

    /// Forces every output fully off in a single write (`ALL_LED_OFF_H = 0x10`).
    ///
    /// Used by the emergency stop (ADR 0007): motors free-wheel, servos stop
    /// receiving pulses. The register configuration is kept.
    ///
    /// # Errors
    /// Returns the bus error.
    pub fn all_off(&mut self) -> Result<(), I2C::Error> {
        self.write_register(ALL_LED_OFF_H, FULL_OFF)
    }

    /// Converts a servo pulse width into ticks at the configured frequency:
    /// `ticks = pulse_µs × 4096 × f / 1 000 000`, truncated like the Freenove
    /// `int()` (at 50 Hz: `pulse × 4096 / 20 000`, about 4.9 µs per tick).
    #[must_use]
    pub fn ticks_for_pulse(&self, pulse: PulseWidth) -> Ticks {
        let ticks = u64::from(pulse.as_micros())
            * u64::from(TICKS_PER_PERIOD)
            * u64::from(self.frequency.hertz())
            / 1_000_000;
        Ticks::saturating(u16::try_from(ticks).unwrap_or(u16::MAX))
    }

    /// Gives the bus back.
    #[must_use]
    pub fn release(self) -> I2C {
        self.i2c
    }

    fn write_register(&mut self, register: u8, value: u8) -> Result<(), I2C::Error> {
        self.i2c.write(self.address.get(), &[register, value])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_mock::eh1::delay::NoopDelay;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    const ADDR: u8 = 0x40;

    fn address() -> I2cAddress {
        I2cAddress::new_const(ADDR)
    }

    #[test]
    fn prescale_matches_freenove_and_bounds() {
        assert_eq!(prescale_for(PwmFrequency::SERVO_50_HZ), 121);
        assert_eq!(prescale_for(PwmFrequency::try_from(24).unwrap()), 253);
        assert_eq!(prescale_for(PwmFrequency::try_from(1526).unwrap()), 3);
        // 25 MHz / (4096 × 1000) = 6.1 → 6 − 1 = 5.
        assert_eq!(prescale_for(PwmFrequency::try_from(1000).unwrap()), 5);
    }

    #[test]
    fn init_cuts_outputs_then_sets_prescaler() {
        let mut i2c = Mock::new(&[
            Transaction::write(ADDR, vec![0xFD, 0x10]),
            Transaction::write(ADDR, vec![0x00, 0x30]),
            Transaction::write(ADDR, vec![0xFE, 121]),
            Transaction::write(ADDR, vec![0x00, 0x20]),
            Transaction::write(ADDR, vec![0x00, 0xA0]),
        ]);
        let chip = Pca9685::init(
            i2c.clone(),
            address(),
            PwmFrequency::SERVO_50_HZ,
            &mut NoopDelay::new(),
        )
        .unwrap();
        assert_eq!(chip.frequency(), PwmFrequency::SERVO_50_HZ);
        i2c.done();
    }

    #[test]
    fn single_channel_write_uses_on_zero_off_ticks() {
        let mut i2c = Mock::new(&[
            // Channel 1: registers 0x0A..0x0D, OFF = 4095 = 0x0FFF.
            Transaction::write(ADDR, vec![0x0A, 0x00, 0x00, 0xFF, 0x0F]),
            // Channel 15: register 0x42.
            Transaction::write(ADDR, vec![0x42, 0x00, 0x00, 0x00, 0x00]),
        ]);
        let mut chip = Pca9685::attach(i2c.clone(), address(), PwmFrequency::SERVO_50_HZ);
        chip.set_channel(PwmChannel::new_const(1), Ticks::MAX)
            .unwrap();
        chip.set_channel(PwmChannel::new_const(15), Ticks::ZERO)
            .unwrap();
        i2c.done();
    }

    #[test]
    fn contiguous_channels_go_in_one_transaction() {
        let mut i2c = Mock::new(&[Transaction::write(
            ADDR,
            vec![
                0x0E, // LED2_ON_L
                0x00, 0x00, 0x34, 0x02, // ch2: 0x234
                0x00, 0x00, 0x00, 0x00, // ch3: 0
            ],
        )]);
        let mut chip = Pca9685::attach(i2c.clone(), address(), PwmFrequency::SERVO_50_HZ);
        chip.set_channels(
            PwmChannel::new_const(2),
            &[Ticks::try_from(0x234).unwrap(), Ticks::ZERO],
        )
        .unwrap();
        i2c.done();
    }

    #[test]
    #[should_panic(expected = "past channel 15")]
    fn run_past_last_channel_panics() {
        let i2c = Mock::new(&[]);
        let mut chip = Pca9685::attach(i2c, address(), PwmFrequency::SERVO_50_HZ);
        let _ = chip.set_channels(PwmChannel::new_const(15), &[Ticks::ZERO, Ticks::ZERO]);
    }

    #[test]
    fn all_off_sets_full_off_bit() {
        let mut i2c = Mock::new(&[Transaction::write(ADDR, vec![0xFD, 0x10])]);
        let mut chip = Pca9685::attach(i2c.clone(), address(), PwmFrequency::SERVO_50_HZ);
        chip.all_off().unwrap();
        i2c.done();
    }

    #[test]
    fn pulse_conversion_matches_materiel_md() {
        let i2c = Mock::new(&[]);
        let chip = Pca9685::attach(i2c, address(), PwmFrequency::SERVO_50_HZ);
        // 1500 µs × 4096 / 20 000 = 307.2 → 307.
        assert_eq!(
            chip.ticks_for_pulse(PulseWidth::from_micros(1500)).get(),
            307
        );
        // 1389 µs → 284.4 → 284 ; 1611 µs → 329.9 → 329.
        assert_eq!(
            chip.ticks_for_pulse(PulseWidth::from_micros(1389)).get(),
            284
        );
        assert_eq!(
            chip.ticks_for_pulse(PulseWidth::from_micros(1611)).get(),
            329
        );
        // A pulse longer than the period saturates.
        assert_eq!(
            chip.ticks_for_pulse(PulseWidth::from_micros(30_000)),
            Ticks::MAX
        );
        // No transaction expected: the conversion is pure.
        let mut i2c = chip.release();
        i2c.done();
    }

    #[test]
    fn bus_errors_are_returned() {
        use embedded_hal::i2c::ErrorKind;
        let mut i2c =
            Mock::new(&[Transaction::write(ADDR, vec![0xFD, 0x10]).with_error(ErrorKind::Other)]);
        let mut chip = Pca9685::attach(i2c.clone(), address(), PwmFrequency::SERVO_50_HZ);
        assert_eq!(chip.all_off(), Err(ErrorKind::Other));
        i2c.done();
    }
}
