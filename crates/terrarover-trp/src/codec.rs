//! Encoding of a [`Frame`] into the plaintext of one Noise message
//! (ADR 0015 § 4).
//!
//! `postcard` is compact (varints, no field names) and has no allocation
//! surprise. Decoding is **strict**: trailing bytes are an error, so that two
//! peers can never disagree on what a message contained.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::TrpError;
use crate::wire::Frame;

/// Largest Noise message (the Noise specification limit).
pub const MAX_NOISE_MESSAGE: usize = 65_535;

/// Size of the authentication tag that Noise adds to each transport message.
pub const TAG_LEN: usize = 16;

/// Largest plaintext of one transport message.
pub const MAX_PLAINTEXT: usize = MAX_NOISE_MESSAGE - TAG_LEN;

/// Encodes a frame.
///
/// # Errors
/// [`TrpError::FrameTooLarge`] if the encoded frame does not fit in one
/// Noise message; [`TrpError::Encode`] on a serialization failure.
pub fn encode<M: Serialize>(frame: &Frame<M>) -> Result<Vec<u8>, TrpError> {
    let bytes = postcard::to_allocvec(frame).map_err(TrpError::Encode)?;
    if bytes.len() > MAX_PLAINTEXT {
        return Err(TrpError::FrameTooLarge {
            size: bytes.len(),
            max: MAX_PLAINTEXT,
        });
    }
    Ok(bytes)
}

/// Decodes a frame, refusing trailing bytes and out-of-range values.
///
/// # Errors
/// [`TrpError::Decode`] if the bytes do not start with a valid frame,
/// [`TrpError::TrailingBytes`] if bytes are left after it.
pub fn decode<M: DeserializeOwned>(bytes: &[u8]) -> Result<Frame<M>, TrpError> {
    let (frame, rest) = postcard::take_from_bytes(bytes)?;
    if rest.is_empty() {
        Ok(frame)
    } else {
        Err(TrpError::TrailingBytes(rest.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{
        Channel, ClientMessage, Event, Hello, Line, Permille, Range, ServerMessage, State,
        Telemetry, Timing, VersionRange, Welcome,
    };

    fn power(value: i16) -> Permille {
        Permille::try_from(value).unwrap()
    }

    /// The encoding examples of `docs/protocole-trp.md` § 4: a third-party
    /// client relies on them, so they are part of the contract.
    #[test]
    fn documented_encoding_examples_hold() {
        let hello = Frame {
            seq: 1,
            message: ClientMessage::Hello(Hello {
                versions: VersionRange::CURRENT,
                channel: Channel::Control,
                takeover: false,
            }),
        };
        assert_eq!(
            encode(&hello).unwrap(),
            [0x01, 0x00, 0x01, 0x01, 0x00, 0x00]
        );
        let welcome = Frame {
            seq: 1,
            message: ServerMessage::Welcome(Welcome {
                version: 1,
                timing: Timing::default(),
            }),
        };
        assert_eq!(
            encode(&welcome).unwrap(),
            [0x01, 0x00, 0x01, 0xC8, 0x01, 0xE8, 0x07, 0xAC, 0x02]
        );
        let ping = Frame {
            seq: 2,
            message: ClientMessage::Ping { client_ms: 42 },
        };
        assert_eq!(encode(&ping).unwrap(), [0x02, 0x0B, 0x2A]);
        let drive = Frame {
            seq: 5,
            message: ClientMessage::Drive {
                throttle: power(-1000),
                turn: Permille::ZERO,
            },
        };
        // `i16` values are zigzag varints: -1000 → 1999 → `CF 0F`.
        assert_eq!(encode(&drive).unwrap(), [0x05, 0x01, 0xCF, 0x0F, 0x00]);
        // A third-party client decodes them too: the bytes read back the same.
        assert_eq!(
            decode::<ClientMessage>(&[0x01, 0x00, 0x01, 0x01, 0x00, 0x00]).unwrap(),
            hello
        );
        assert_eq!(
            decode::<ServerMessage>(&[0x01, 0x00, 0x01, 0xC8, 0x01, 0xE8, 0x07, 0xAC, 0x02])
                .unwrap(),
            welcome
        );
        assert_eq!(decode::<ClientMessage>(&[0x02, 0x0B, 0x2A]).unwrap(), ping);
        assert_eq!(
            decode::<ClientMessage>(&[0x05, 0x01, 0xCF, 0x0F, 0x00]).unwrap(),
            drive
        );
    }

    #[test]
    fn frames_round_trip() {
        let client = Frame {
            seq: 7,
            message: ClientMessage::Drive {
                throttle: power(500),
                turn: power(-250),
            },
        };
        assert_eq!(
            decode::<ClientMessage>(&encode(&client).unwrap()).unwrap(),
            client
        );

        let server = Frame {
            seq: 1,
            message: ServerMessage::Event(Event::Telemetry(Telemetry {
                state: State::Idle,
                battery_mv: Some(7_400),
                range: Range::Millimetres(253),
                line: Some(Line::default()),
                left: Permille::ZERO,
                right: Permille::ZERO,
            })),
        };
        assert_eq!(
            decode::<ServerMessage>(&encode(&server).unwrap()).unwrap(),
            server
        );
    }

    #[test]
    fn drive_orders_are_small() {
        // Sent at 10 Hz: a few bytes, not a JSON document.
        let frame = Frame {
            seq: 1_000,
            message: ClientMessage::Drive {
                throttle: power(1000),
                turn: power(-1000),
            },
        };
        assert!(encode(&frame).unwrap().len() <= 8);
    }

    #[test]
    fn out_of_range_values_are_refused_at_decoding() {
        // Same layout as `Drive { throttle, turn }`, with a raw 1001.
        let raw = postcard::to_allocvec(&(3_u32, 1_u32, 1001_i16, 0_i16)).unwrap();
        assert!(matches!(
            decode::<ClientMessage>(&raw),
            Err(TrpError::Decode(_))
        ));
    }

    #[test]
    fn trailing_bytes_and_garbage_are_refused() {
        let mut bytes = encode(&Frame {
            seq: 1,
            message: ClientMessage::Stop,
        })
        .unwrap();
        bytes.push(0);
        assert!(matches!(
            decode::<ClientMessage>(&bytes),
            Err(TrpError::TrailingBytes(1))
        ));
        assert!(decode::<ClientMessage>(&[0xff; 3]).is_err());
        assert!(decode::<ClientMessage>(&[]).is_err());
    }

    #[test]
    fn oversized_frames_are_refused() {
        let frame = Frame {
            seq: 1,
            message: ServerMessage::Video(crate::wire::VideoChunk {
                frame: 1,
                index: 0,
                count: 1,
                data: vec![0; MAX_PLAINTEXT],
            }),
        };
        assert!(matches!(
            encode(&frame),
            Err(TrpError::FrameTooLarge { .. })
        ));
    }
}
