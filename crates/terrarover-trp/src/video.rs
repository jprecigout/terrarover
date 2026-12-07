//! Splitting a JPEG image into [`VideoChunk`]s and reassembling it
//! (ADR 0015 § 8).
//!
//! One image can exceed the 65 535-byte limit of a Noise message, so it is
//! cut into pieces of at most [`MAX_CHUNK_DATA`] bytes. The receiver keeps
//! only the image being received: a piece of a newer image discards the
//! older one (no queue, the rover skips images rather than lagging).

use crate::wire::VideoChunk;

/// Largest data size of one piece (60 KiB): leaves room for the frame header
/// and the Noise tag under the 65 535-byte limit.
pub const MAX_CHUNK_DATA: usize = 60 * 1024;

/// Largest image accepted, in bytes (`u16::MAX` pieces would be 3.9 GiB;
/// a camera JPEG is a few tens of KiB). Bounds the receiver memory.
pub const MAX_IMAGE: usize = 4 * 1024 * 1024;

/// Why an image cannot be split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SplitError {
    /// Empty image.
    #[error("empty image")]
    Empty,
    /// Image larger than [`MAX_IMAGE`].
    #[error("image of {0} bytes exceeds the limit")]
    TooLarge(usize),
}

/// Cuts `image` (number `frame`) into pieces.
///
/// # Errors
/// [`SplitError`] for an empty or oversized image.
pub fn split(frame: u32, image: &[u8]) -> Result<Vec<VideoChunk>, SplitError> {
    if image.is_empty() {
        return Err(SplitError::Empty);
    }
    if image.len() > MAX_IMAGE {
        return Err(SplitError::TooLarge(image.len()));
    }
    let pieces = image.chunks(MAX_CHUNK_DATA);
    // Cannot fail: `MAX_IMAGE / MAX_CHUNK_DATA` is far below `u16::MAX`.
    let count = u16::try_from(pieces.len()).map_err(|_| SplitError::TooLarge(image.len()))?;
    Ok(pieces
        .zip(0..)
        .map(|(data, index)| VideoChunk {
            frame,
            index,
            count,
            data: data.to_vec(),
        })
        .collect())
}

/// Reassembles images on the receiving side.
///
/// Every field of a piece comes from the network: nothing here may panic or
/// grow without bound, whatever the peer sends.
#[derive(Debug, Default)]
pub struct Assembler {
    /// Image being received (or last image seen).
    frame: Option<u32>,
    /// Number of pieces of that image.
    count: u16,
    /// Index of the next expected piece; `None`: nothing expected until the
    /// first piece of a newer image (current image complete or dropped).
    next: Option<u16>,
    image: Vec<u8>,
}

impl Assembler {
    /// Creates an empty assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a piece; returns the complete image when its last piece arrives.
    ///
    /// Pieces of an image arrive in order (one ordered Noise session). The
    /// first piece of a newer image restarts the assembly. Anything else
    /// unexpected (older image, wrong index, inconsistent count, empty or
    /// oversized piece, image over [`MAX_IMAGE`]) drops the current image.
    #[must_use]
    pub fn push(&mut self, chunk: VideoChunk) -> Option<Vec<u8>> {
        let well_formed = chunk.count > 0
            && chunk.index < chunk.count
            && !chunk.data.is_empty()
            && chunk.data.len() <= MAX_CHUNK_DATA;
        if !well_formed {
            self.drop_image();
            return None;
        }
        let newer = self.frame.is_none_or(|current| chunk.frame > current);
        if newer && chunk.index == 0 {
            self.frame = Some(chunk.frame);
            self.count = chunk.count;
            self.next = Some(0);
            self.image.clear();
        }
        let expected = self.frame == Some(chunk.frame)
            && self.next == Some(chunk.index)
            && chunk.count == self.count
            && self.image.len() + chunk.data.len() <= MAX_IMAGE;
        if !expected {
            self.drop_image();
            return None;
        }
        self.image.extend_from_slice(&chunk.data);
        // `index < count <= u16::MAX`, so `index + 1` cannot overflow.
        let following = chunk.index + 1;
        if following == self.count {
            self.next = None;
            Some(std::mem::take(&mut self.image))
        } else {
            self.next = Some(following);
            None
        }
    }

    /// Forgets the current image until the first piece of a newer one.
    fn drop_image(&mut self) {
        self.next = None;
        self.image.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn small_image_is_one_piece() {
        let pieces = split(3, &image(1_000)).unwrap();
        assert_eq!(pieces.len(), 1);
        assert_eq!(
            (pieces[0].frame, pieces[0].index, pieces[0].count),
            (3, 0, 1)
        );
        let mut assembler = Assembler::new();
        assert_eq!(assembler.push(pieces[0].clone()), Some(image(1_000)));
        // A duplicate of a complete image is ignored.
        assert_eq!(assembler.push(pieces[0].clone()), None);
    }

    #[test]
    fn large_image_is_split_and_reassembled() {
        let original = image(MAX_CHUNK_DATA * 2 + 10);
        let pieces = split(1, &original).unwrap();
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|p| p.data.len() <= MAX_CHUNK_DATA));
        let mut assembler = Assembler::new();
        let mut result = None;
        for piece in pieces {
            result = assembler.push(piece);
        }
        assert_eq!(result, Some(original));
    }

    #[test]
    fn newer_image_replaces_an_incomplete_one() {
        let old = split(1, &image(MAX_CHUNK_DATA + 1)).unwrap();
        let new = split(2, &image(10)).unwrap();
        let mut assembler = Assembler::new();
        assert_eq!(assembler.push(old[0].clone()), None);
        assert_eq!(assembler.push(new[0].clone()), Some(image(10)));
        // The rest of the old image is ignored.
        assert_eq!(assembler.push(old[1].clone()), None);
    }

    #[test]
    fn missing_piece_drops_the_image() {
        let pieces = split(1, &image(MAX_CHUNK_DATA * 2 + 1)).unwrap();
        let mut assembler = Assembler::new();
        assert_eq!(assembler.push(pieces[0].clone()), None);
        assert_eq!(assembler.push(pieces[2].clone()), None);
        assert_eq!(assembler.push(pieces[1].clone()), None);
    }

    fn piece(frame: u32, index: u16, count: u16, len: usize) -> VideoChunk {
        VideoChunk {
            frame,
            index,
            count,
            data: vec![1; len],
        }
    }

    #[test]
    fn malformed_pieces_never_panic_and_drop_the_image() {
        let mut assembler = Assembler::new();
        assert_eq!(assembler.push(piece(5, 0, 3, 10)), None);
        // Skipped index: image dropped.
        assert_eq!(assembler.push(piece(5, 2, 3, 10)), None);
        // Hostile pieces after the drop: index at the limit, zero count,
        // index past the count, empty or oversized data.
        for hostile in [
            piece(5, u16::MAX, 3, 10),
            piece(5, u16::MAX, u16::MAX, 10),
            piece(6, 0, 0, 10),
            piece(6, 3, 3, 10),
            piece(6, 0, 1, 0),
            piece(6, 0, 1, MAX_CHUNK_DATA + 1),
        ] {
            assert_eq!(assembler.push(hostile), None);
        }
        // A well-formed newer image is still accepted.
        assert_eq!(assembler.push(piece(7, 0, 1, 4)), Some(vec![1; 4]));
    }

    #[test]
    fn last_index_of_the_largest_count_completes_without_overflow() {
        let mut assembler = Assembler::new();
        assembler.frame = Some(1);
        assembler.count = u16::MAX;
        assembler.next = Some(u16::MAX - 1);
        assert_eq!(
            assembler.push(piece(1, u16::MAX - 1, u16::MAX, 2)),
            Some(vec![1; 2])
        );
    }

    #[test]
    fn empty_or_oversized_images_are_refused() {
        assert_eq!(split(1, &[]), Err(SplitError::Empty));
        assert_eq!(
            split(1, &vec![0; MAX_IMAGE + 1]),
            Err(SplitError::TooLarge(MAX_IMAGE + 1))
        );
    }

    #[test]
    fn largest_piece_fits_in_one_noise_message() {
        let piece = split(u32::MAX, &image(MAX_CHUNK_DATA)).unwrap().remove(0);
        let frame = crate::wire::Frame {
            seq: u32::MAX,
            message: crate::wire::ServerMessage::Video(piece),
        };
        assert!(crate::codec::encode(&frame).is_ok());
    }
}
