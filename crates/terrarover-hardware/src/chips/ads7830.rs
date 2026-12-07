//! Generic driver of the TI ADS7830 8-bit, 8-channel analog-to-digital converter.
//!
//! Protocol (`docs/materiel.md` § 5): the command byte selecting the channel
//! is written, then one conversion byte is read. Each conversion is one I²C
//! transaction (write, repeated start, read, like the SMBus
//! `read_byte_data` call), so a shared bus can never slip another device's
//! transfer between the command and its result. The Freenove code re-reads
//! until two consecutive values are equal, without limit; this driver bounds
//! the number of attempts and reports an error beyond it.

use std::num::NonZeroU8;

use embedded_hal::i2c::I2c;

use super::{AdcChannel, I2cAddress};

/// Base command: single-ended input (SD = 1) and power-down bits PD = `01`
/// (internal reference off, converter on), as in the Freenove code.
const COMMAND_BASE: u8 = 0x84;

/// Command byte selecting `channel` in single-ended mode.
///
/// The ADS7830 numbers its single-ended inputs in an interleaved order
/// (C2..C0 = 0, 4, 1, 5, 2, 6, 3, 7 for inputs 0..7), hence the bit shuffle
/// `((ch << 2) | (ch >> 1)) & 7` taken from the Freenove code: channel 0 gives
/// `0x84`, 1 gives `0xC4`, 2 gives `0x94`.
#[must_use]
pub fn command_byte(channel: AdcChannel) -> u8 {
    let ch = channel.get();
    COMMAND_BASE | ((((ch << 2) | (ch >> 1)) & 0x07) << 4)
}

/// Error of an [`Ads7830`] read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Ads7830Error<E> {
    /// The I²C transaction failed.
    #[error("I2C bus error: {0:?}")]
    Bus(E),
    /// No two consecutive conversions were equal within the attempt budget.
    #[error("readings did not stabilise after {attempts} attempts")]
    Unstable {
        /// Number of read pairs performed.
        attempts: u8,
    },
}

/// Handle on one ADS7830.
#[derive(Debug)]
pub struct Ads7830<I2C> {
    i2c: I2C,
    address: I2cAddress,
    max_attempts: NonZeroU8,
}

impl<I2C: I2c> Ads7830<I2C> {
    /// Creates a handle; no bus access happens until [`Ads7830::read`].
    ///
    /// `max_attempts` is the number of read pairs tried before giving up.
    #[must_use]
    pub fn new(i2c: I2C, address: I2cAddress, max_attempts: NonZeroU8) -> Self {
        Self {
            i2c,
            address,
            max_attempts,
        }
    }

    /// Converts `channel` and returns the raw 8-bit value (`0..=255`, full
    /// scale = reference voltage).
    ///
    /// # Errors
    /// [`Ads7830Error::Bus`] on an I²C failure, [`Ads7830Error::Unstable`] if
    /// no two consecutive values matched within `max_attempts` pairs.
    pub fn read(&mut self, channel: AdcChannel) -> Result<u8, Ads7830Error<I2C::Error>> {
        let command = command_byte(channel);
        // Two equal consecutive conversions filter out the occasional glitch
        // seen on this board (Freenove behaviour), bounded here.
        for _ in 0..self.max_attempts.get() {
            let first = self.convert(command)?;
            let second = self.convert(command)?;
            if first == second {
                return Ok(first);
            }
        }
        Err(Ads7830Error::Unstable {
            attempts: self.max_attempts.get(),
        })
    }

    /// Gives the bus back.
    #[must_use]
    pub fn release(self) -> I2C {
        self.i2c
    }

    /// One conversion in a single transaction: command, repeated start, read.
    fn convert(&mut self, command: u8) -> Result<u8, Ads7830Error<I2C::Error>> {
        let mut byte = [0_u8; 1];
        self.i2c
            .write_read(self.address.get(), &[command], &mut byte)
            .map_err(Ads7830Error::Bus)?;
        Ok(byte[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal::i2c::ErrorKind;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};

    const ADDR: u8 = 0x48;

    fn adc(i2c: &Mock, attempts: u8) -> Ads7830<Mock> {
        Ads7830::new(
            i2c.clone(),
            I2cAddress::new_const(ADDR),
            NonZeroU8::new(attempts).unwrap(),
        )
    }

    #[test]
    fn command_bytes_match_materiel_md() {
        let bytes: Vec<u8> = (0..8)
            .map(|ch| command_byte(AdcChannel::try_from(ch).unwrap()))
            .collect();
        assert_eq!(bytes, [0x84, 0xC4, 0x94, 0xD4, 0xA4, 0xE4, 0xB4, 0xF4]);
    }

    #[test]
    fn returns_first_stable_pair() {
        let mut i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0x94], vec![120]),
            Transaction::write_read(ADDR, vec![0x94], vec![121]),
            Transaction::write_read(ADDR, vec![0x94], vec![121]),
            Transaction::write_read(ADDR, vec![0x94], vec![121]),
        ]);
        let mut adc = adc(&i2c, 3);
        assert_eq!(adc.read(AdcChannel::new_const(2)), Ok(121));
        i2c.done();
    }

    #[test]
    fn gives_up_after_max_attempts() {
        let mut i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0x84], vec![1]),
            Transaction::write_read(ADDR, vec![0x84], vec![2]),
            Transaction::write_read(ADDR, vec![0x84], vec![3]),
            Transaction::write_read(ADDR, vec![0x84], vec![4]),
        ]);
        let mut adc = adc(&i2c, 2);
        assert_eq!(
            adc.read(AdcChannel::new_const(0)),
            Err(Ads7830Error::Unstable { attempts: 2 })
        );
        i2c.done();
    }

    #[test]
    fn bus_error_is_reported() {
        let i2c = Mock::new(&[
            Transaction::write_read(ADDR, vec![0xC4], vec![0]).with_error(ErrorKind::Other)
        ]);
        let mut adc = adc(&i2c, 1);
        assert_eq!(
            adc.read(AdcChannel::new_const(1)),
            Err(Ads7830Error::Bus(ErrorKind::Other))
        );
        let mut bus = adc.release();
        // Clones share their expectations: one `done()` checks them all.
        bus.done();
        drop(i2c);
    }
}
