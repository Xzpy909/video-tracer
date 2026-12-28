//! What kinds of DV there are, and where the macroblocks of each one belong.

use super::tables;
use crate::picture::ChromaFormat;

/// The size of the blocks that all data is in, and also that of a macroblock.
pub(super) const BLOCK: usize = 80;
/// The number of blocks in a sequence. Those at the start and every 16th after them have
/// something else than video.
const SEQUENCE: usize = 150;
/// The number of macroblocks in a segment.
pub(super) const MACROBLOCKS: usize = 5;
/// The number of segments in a sequence.
const SEGMENTS: usize = 27;

/// A kind of DV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Kind {
    /// Whether there are 50 fields or frames in a second, and not 60.
    is_50: bool,
    system: System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    /// 25 Mbit/s, with this sampling.
    Sd25(ChromaFormat),
    /// 50 Mbit/s: DVCPRO50.
    Sd50,
    /// 100 Mbit/s: DVCPRO HD with 1080 or 720 lines.
    Hd1080,
    Hd720,
}

/// Macroblocks that share their space.
pub(super) struct Segment {
    /// Where its data is.
    pub start: usize,
    /// Where the macroblocks are in the picture, in units of 8 luma samples.
    pub places: [(usize, usize); MACROBLOCKS],
}

impl Kind {
    /// Finds out what a frame is.
    pub fn find(data: &[u8]) -> Option<Kind> {
        // In the pack that describes the source of the video.
        let source = *data.get(5 * BLOCK + 51)?;
        data.get(5 * BLOCK + 56)?;
        let is_50 = data[3] & 0x80 != 0;
        let pal = || {
            // DVCPRO has another application number than other DV.
            System::Sd25(match data[4] & 7 {
                0 => ChromaFormat::Yuv420,
                _ => ChromaFormat::Yuv411,
            })
        };
        let kind = |is_50, system| Some(Kind { is_50, system });
        match (source & 0x1f, is_50) {
            (0, true) => kind(true, pal()),
            // Some files have a wrong first bit.
            (0, false) if source & 0x20 != 0 && data.len() == 12 * SEQUENCE * BLOCK => {
                kind(true, System::Sd25(ChromaFormat::Yuv420))
            }
            (0, false) => kind(false, System::Sd25(ChromaFormat::Yuv411)),
            (1, true) => kind(true, System::Sd25(ChromaFormat::Yuv420)),
            (4, _) => kind(is_50, System::Sd50),
            (0x14, _) => kind(is_50, System::Hd1080),
            (0x18, _) => kind(is_50, System::Hd720),
            // Old versions of QuickTime left the pack out.
            _ if source == 0xff && data[3] & 0x7f == 0x3f => kind(
                is_50,
                System::Sd25(match is_50 {
                    true => ChromaFormat::Yuv420,
                    false => ChromaFormat::Yuv411,
                }),
            ),
            _ => None,
        }
    }

    pub fn size(self) -> (usize, usize) {
        match (self.system, self.is_50) {
            (System::Sd25(_) | System::Sd50, false) => (720, 480),
            (System::Sd25(_) | System::Sd50, true) => (720, 576),
            (System::Hd1080, false) => (1280, 1080),
            (System::Hd1080, true) => (1440, 1080),
            (System::Hd720, _) => (960, 720),
        }
    }

    pub fn chroma(self) -> ChromaFormat {
        match self.system {
            System::Sd25(chroma) => chroma,
            _ => ChromaFormat::Yuv422,
        }
    }

    pub fn is_hd(self) -> bool {
        matches!(self.system, System::Hd1080 | System::Hd720)
    }

    /// The weights of luma and chroma for high definition.
    pub fn weights(self) -> Option<&'static [[u16; 64]; 2]> {
        match self.system {
            System::Hd1080 => Some(&tables::WEIGHTS_1080),
            System::Hd720 => Some(&tables::WEIGHTS_720),
            _ => None,
        }
    }

    /// The number of blocks in a macroblock.
    pub fn blocks(self) -> usize {
        if self.is_hd() { 8 } else { 6 }
    }

    /// The number of bytes for a block of a macroblock.
    pub fn block_size(self, index: usize) -> usize {
        match (self.is_hd(), index) {
            (false, ..4) => 14,
            (true, 6..) => 8,
            _ => 10,
        }
    }

    fn channels(self) -> usize {
        match self.system {
            System::Sd25(_) => 1,
            System::Sd50 | System::Hd720 => 2,
            System::Hd1080 => 4,
        }
    }

    /// The number of sequences in each channel.
    fn sequences(self) -> usize {
        if self.is_50 { 12 } else { 10 }
    }

    /// The size of a frame.
    pub fn bytes(self) -> usize {
        self.channels() * self.sequences() * SEQUENCE * BLOCK
    }

    /// All segments that have video.
    pub fn segments(self) -> Vec<Segment> {
        let mut segments = Vec::new();
        for channel in 0..self.channels() {
            for sequence in 0..self.sequences() {
                let is_empty = match (self.system, self.is_50) {
                    (System::Hd1080, true) => channel > 0 && sequence == 11,
                    (System::Hd720, true) => sequence > 9,
                    _ => false,
                };
                if is_empty {
                    continue;
                }
                let first = (channel * self.sequences() + sequence) * SEQUENCE;
                for number in 0..SEGMENTS {
                    // After six other blocks there is one with sound before each 15.
                    let start = first + 6 + 5 * number + number / 3 + 1;
                    segments.push(Segment {
                        start: start * BLOCK,
                        places: std::array::from_fn(|index| {
                            self.place(channel, sequence, number, index)
                        }),
                    });
                }
            }
        }
        segments
    }

    /// Where a macroblock of a segment belongs. They are spread over the picture, so that a
    /// scratch in the tape does not hit all of them.
    fn place(
        self,
        channel: usize,
        sequence: usize,
        segment: usize,
        index: usize,
    ) -> (usize, usize) {
        // Each segment has one macroblock from each of five columns.
        let row_offset = [2, 6, 8, 0, 4][index];
        let column = [2, 1, 3, 0, 4][index];
        let turning = |at: usize, count: usize| match at / count % 2 {
            0 => at % count,
            _ => count - 1 - at % count,
        };
        match self.system {
            System::Hd1080 if self.is_50 => {
                if channel == 0 && sequence == 11 {
                    // The first and the last rows have these.
                    let at = 27 * index + segment;
                    return match at {
                        ..90 => (2 * at, 0),
                        _ => (4 * (at - 90), 134),
                    };
                }
                let number = SEGMENTS * (11 * channel + sequence) + segment;
                let row = (4 * channel + number + row_offset) % 11;
                let at = number / 11 % 27;
                let x = 18 * column + 9 * (channel & 1) + at % 9;
                let y = 2 * (3 * row + at / 9) + (channel >> 1) + 1;
                (2 * x, 2 * y)
            }
            System::Hd1080 => {
                let number = SEGMENTS * (10 * channel + sequence) + segment;
                let row = (4 * channel + sequence / 5 + 2 * number + row_offset) % 10;
                let at = number / 5 % 27;
                let x = 18 * column + 9 * (channel & 1) + at % 9;
                let y = 2 * (3 * row + at / 9) + (channel >> 1) + 4;
                if x < 80 {
                    return (2 * x, 2 * y);
                }
                // What is too far to the right fills the first and the last rows.
                let right = x - 80;
                match y {
                    ..36 => (2 * (10 * ((y - 4) / 4) + right), 2 * ((y - 4) % 4)),
                    36..60 => (2 * (10 * ((y - 36) / 3) + right), 2 * (64 + (y - 36) % 3)),
                    _ => (2 * (20 * (y - 60) + 2 * right), 134),
                }
            }
            System::Hd720 => {
                let number = SEGMENTS * (10 * channel + sequence) + segment;
                let row = (4 * channel + sequence / 5 + 2 * number + row_offset) % 10;
                // Every second row starts and ends in the middle of a row of macroblocks.
                let at = number / 5 % 27 + 3 * (row & 1);
                let x = 12 * column + 6 * (channel & 1) + at % 6;
                (2 * x, 2 * ((9 * row).div_ceil(2) + at / 6 - (row & 1)))
            }
            System::Sd50 => {
                let row = 2 * ((sequence + row_offset) % self.sequences()) + channel;
                let x = 9 * column + segment / 3;
                (2 * x, 3 * row + turning(segment, 3))
            }
            System::Sd25(ChromaFormat::Yuv420) => {
                let row = (sequence + row_offset) % self.sequences();
                let x = 9 * column + segment / 3;
                (2 * x, 2 * (3 * row + turning(segment, 3)))
            }
            System::Sd25(_) => {
                let row = (sequence + row_offset) % self.sequences();
                // Columns of 27 macroblocks do not have whole rows of them.
                let at = segment + if matches!(index, 1 | 2) { 3 } else { 0 };
                let x = [9, 4, 13, 0, 18][index] + at / 6;
                let y = turning(at, 6);
                match x {
                    // Those at the right edge are half as wide and twice as high.
                    22 => (4 * x, 6 * row + 2 * y),
                    _ => (4 * x, 6 * row + y),
                }
            }
        }
    }

    /// Frames with 720 lines have the data of two frames in each group, and the second
    /// one has its own places.
    pub fn real_place(self, (x, y): (usize, usize), is_second_half: bool) -> (usize, usize) {
        match self.system {
            System::Hd720 if !is_second_half => match y {
                18.. => (x, y - 18),
                _ => (x, y + 72),
            },
            _ => (x, y),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_is_used_once() {
        let mut systems = vec![System::Sd50, System::Hd1080, System::Hd720];
        systems.extend([ChromaFormat::Yuv420, ChromaFormat::Yuv411].map(System::Sd25));
        for (system, is_50) in systems.iter().flat_map(|&s| [(s, false), (s, true)]) {
            if (system, is_50) == (System::Sd25(ChromaFormat::Yuv420), false) {
                continue;
            }
            let kind = Kind { is_50, system };
            let (width, height) = kind.size();
            for is_second_half in [false, true] {
                let mut places: Vec<_> = kind
                    .segments()
                    .iter()
                    .flat_map(|segment| segment.places)
                    .map(|place| kind.real_place(place, is_second_half))
                    .collect();
                let count = places.len();
                places.sort();
                places.dedup();
                assert_eq!(places.len(), count);
                assert!(places.iter().all(|&(x, y)| 8 * x < width && 8 * y < height));
                let pixels = if system == System::Sd50 { 128 } else { 256 };
                assert_eq!(count * pixels, width * height, "{kind:?}");
            }
        }
    }
}
