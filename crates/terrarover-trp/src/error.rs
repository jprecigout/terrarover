//! Error type of the protocol.

use crate::wire::GoodbyeReason;

/// Why a protocol operation failed.
///
/// Every error is fatal for the session: the transport must be closed (and,
/// on the rover, `LinkLost` sent if the session was driving, ADR 0015 § 4).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TrpError {
    /// Noise handshake or decryption failure: wrong pre-shared key, or a
    /// message altered, replayed, dropped or reordered.
    #[error("noise failure: {0}")]
    Noise(#[from] snow::Error),
    /// The plaintext is not a valid frame (bad encoding, out-of-range value,
    /// unknown enum variant).
    #[error("invalid frame: {0}")]
    Decode(#[from] postcard::Error),
    /// Bytes left after a valid frame.
    #[error("{0} trailing bytes after the frame")]
    TrailingBytes(usize),
    /// A frame could not be serialized.
    #[error("cannot encode the frame: {0}")]
    Encode(postcard::Error),
    /// The frame does not fit in one Noise message.
    #[error("frame of {size} bytes exceeds the {max}-byte limit")]
    FrameTooLarge {
        /// Size of the encoded frame.
        size: usize,
        /// Largest accepted size.
        max: usize,
    },
    /// A frame number does not follow the previous one.
    #[error("frame number {got} after {previous}")]
    SequenceOutOfOrder {
        /// Previous frame number.
        previous: u32,
        /// Offending frame number.
        got: u32,
    },
    /// The frame counter of this side would wrap (2^32 frames in one session).
    #[error("frame counter exhausted")]
    SequenceExhausted,
    /// A message that is not valid at this point of the session.
    #[error("unexpected message: {0}")]
    UnexpectedMessage(&'static str),
    /// The rover chose a version outside the range the client offered.
    #[error("no common protocol version")]
    NoCommonVersion,
    /// A message of the other channel (e.g. a video piece on the control
    /// session).
    #[error("message not valid on the {0:?} channel")]
    WrongChannel(crate::wire::Channel),
    /// The peer closed the session.
    #[error("session closed by the peer: {0:?}")]
    Closed(GoodbyeReason),
    /// The text form of a pre-shared key is invalid.
    #[error("invalid pre-shared key: {0}")]
    InvalidPsk(&'static str),
}
