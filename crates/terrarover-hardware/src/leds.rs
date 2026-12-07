//! [`LedStrip`] adapter: WS2812 LEDs driven through the SPI MOSI line.
//!
//! WS2812 protocol trick used by the Freenove "connect board v2"
//! (`docs/materiel.md` § 7): at 6.4 MHz, one SPI byte lasts 1.25 µs, the
//! length of one WS2812 bit. Each colour bit becomes one SPI byte whose
//! leading ones set the high time:
//!
//! - `0` → `0b1000_0000` (`0x80`): 0.156 µs high, 1.09 µs low;
//! - `1` → `0b1111_1000` (`0xF8`): 0.78 µs high, 0.47 µs low.
//!
//! Bits are sent most significant first, colours in the strip order (GRB on
//! the kit). The idle-low MOSI line after the transfer provides the latch
//! (reset) time, as in the Freenove code.

use embedded_hal::spi::SpiDevice;
use terrarover_core::ports::{LedStrip, PortError};
use terrarover_core::units::Rgb;

use crate::error::communication;

/// Device name reported in [`PortError`]s.
const DEVICE: &str = "spi-ws2812";

/// SPI byte encoding a WS2812 `0` bit.
const BIT_ZERO: u8 = 0x80;
/// SPI byte encoding a WS2812 `1` bit.
const BIT_ONE: u8 = 0xF8;
/// SPI bytes per LED: 3 colours × 8 bits.
const BYTES_PER_LED: usize = 24;

/// Order in which the strip expects the colour components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ColorOrder {
    /// Green, red, blue (WS2812 on the connect board v2).
    #[default]
    Grb,
    /// Red, green, blue.
    Rgb,
}

impl ColorOrder {
    fn components(self, color: Rgb) -> [u8; 3] {
        match self {
            Self::Grb => [color.g, color.r, color.b],
            Self::Rgb => [color.r, color.g, color.b],
        }
    }
}

/// Encodes `count` LEDs into `out` (cleared first): `colors` beyond `count`
/// are ignored, missing ones are sent as off.
pub fn encode(colors: &[Rgb], count: usize, order: ColorOrder, out: &mut Vec<u8>) {
    out.clear();
    let padded = colors.iter().copied().chain(std::iter::repeat(Rgb::OFF));
    for color in padded.take(count) {
        for component in order.components(color) {
            for bit in (0..8).rev() {
                out.push(if component & (1 << bit) != 0 {
                    BIT_ONE
                } else {
                    BIT_ZERO
                });
            }
        }
    }
}

/// [`LedStrip`] on an SPI device configured in mode 0 at 6.4 MHz.
///
/// Adapter pattern, and RAII: dropping it turns the LEDs off.
#[derive(Debug)]
pub struct SpiWs2812<S: SpiDevice> {
    spi: S,
    count: usize,
    order: ColorOrder,
    /// Reused between frames so that writing does not allocate.
    buffer: Vec<u8>,
}

impl<S: SpiDevice> SpiWs2812<S> {
    /// Creates the adapter for `count` LEDs; nothing is sent yet.
    #[must_use]
    pub fn new(spi: S, count: usize, order: ColorOrder) -> Self {
        Self {
            spi,
            count,
            order,
            buffer: Vec::with_capacity(count * BYTES_PER_LED),
        }
    }

    fn send(&mut self, colors: &[Rgb]) -> Result<(), S::Error> {
        encode(colors, self.count, self.order, &mut self.buffer);
        self.spi.write(&self.buffer)
    }
}

impl<S: SpiDevice + Send> LedStrip for SpiWs2812<S> {
    fn led_count(&self) -> usize {
        self.count
    }

    fn write(&mut self, colors: &[Rgb]) -> Result<(), PortError> {
        self.send(colors)
            .map_err(|error| communication(DEVICE, "write LED frame", &error))
    }
}

impl<S: SpiDevice> Drop for SpiWs2812<S> {
    /// Turns every LED off; errors are logged, never propagated.
    fn drop(&mut self) {
        if let Err(error) = self.send(&[]) {
            tracing::warn!(?error, "could not turn the LEDs off on drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_hal_mock::eh1::spi::{Mock, Transaction};

    fn frame(bytes: Vec<u8>) -> [Transaction<u8>; 3] {
        [
            Transaction::transaction_start(),
            Transaction::write_vec(bytes),
            Transaction::transaction_end(),
        ]
    }

    #[test]
    fn encodes_grb_msb_first() {
        let mut out = Vec::new();
        encode(&[Rgb::new(0x01, 0x80, 0xFF)], 1, ColorOrder::Grb, &mut out);
        let mut expected = vec![BIT_ONE];
        expected.extend([BIT_ZERO; 7]); // G = 0x80
        expected.extend([BIT_ZERO; 7]);
        expected.push(BIT_ONE); // R = 0x01
        expected.extend([BIT_ONE; 8]); // B = 0xFF
        assert_eq!(out, expected);
    }

    #[test]
    fn rgb_order_and_padding() {
        let mut out = Vec::new();
        encode(&[Rgb::RED], 2, ColorOrder::Rgb, &mut out);
        assert_eq!(out.len(), 2 * BYTES_PER_LED);
        assert!(out[..8].iter().all(|&b| b == BIT_ONE));
        assert!(out[8..].iter().all(|&b| b == BIT_ZERO));
        // Extra colours are ignored.
        encode(&[Rgb::RED; 5], 1, ColorOrder::Rgb, &mut out);
        assert_eq!(out.len(), BYTES_PER_LED);
    }

    #[test]
    fn write_sends_one_frame_and_drop_turns_off() {
        let mut on = Vec::new();
        encode(&[Rgb::RED, Rgb::RED], 2, ColorOrder::Grb, &mut on);
        let mut expectations = Vec::new();
        expectations.extend(frame(on));
        expectations.extend(frame(vec![BIT_ZERO; 2 * BYTES_PER_LED]));
        let mut spi = Mock::new(&expectations);
        let mut strip = SpiWs2812::new(spi.clone(), 2, ColorOrder::Grb);
        assert_eq!(strip.led_count(), 2);
        strip.write(&[Rgb::RED, Rgb::RED]).unwrap();
        drop(strip);
        spi.done();
    }
}
