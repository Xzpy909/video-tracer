//! Samples in memory.

use crate::error::{Error, Result};

/// How many samples Cb and Cr have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChromaFormat {
    /// 4:2:0: half as many as luma in each row, in half as many rows. Most
    /// video is like that.
    #[default]
    Yuv420,
    /// 4:2:2: half as many as luma in each row, in as many rows.
    Yuv422,
    /// 4:4:4: as many as luma.
    Yuv444,
}

impl ChromaFormat {
    /// How much smaller than luma a plane is in each direction, as powers of
    /// two.
    pub(crate) fn shifts(self, plane: usize) -> (usize, usize) {
        match (plane, self) {
            (0 | 3, _) | (_, ChromaFormat::Yuv444) => (0, 0),
            (_, ChromaFormat::Yuv422) => (1, 0),
            (_, ChromaFormat::Yuv420) => (1, 1),
        }
    }
}

/// The samples of one plane, without gaps between the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plane<S> {
    pub samples: Vec<S>,
    pub width: usize,
    pub height: usize,
}

/// A picture as the decoders work on it. It consists of whole macroblocks, so it
/// can be larger than what is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picture<S> {
    pub chroma: ChromaFormat,
    /// Y, Cb and Cr, and sometimes how opaque the picture is.
    pub planes: Vec<Plane<S>>,
}

/// Sizes beyond this are taken for damaged data. It is more than 16384x8192.
const MOST_SAMPLES: usize = 1 << 27;

impl<S: Copy> Picture<S> {
    /// A picture with the same value everywhere.
    pub fn new(
        width: usize,
        height: usize,
        chroma: ChromaFormat,
        planes: usize,
        value: S,
    ) -> Result<Picture<S>> {
        check_size(width, height)?;
        let plane = |index| {
            let (x, y) = chroma.shifts(index);
            let (width, height) = (width >> x, height >> y);
            Plane {
                samples: vec![value; width * height],
                width,
                height,
            }
        };
        Ok(Picture {
            chroma,
            planes: (0..planes).map(plane).collect(),
        })
    }
}

/// Refuses sizes that no real video has.
pub(crate) fn check_size(width: usize, height: usize) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::Invalid("the picture has no size"));
    }
    match width.saturating_mul(height) > MOST_SAMPLES {
        true => Err(Error::Unsupported("such a large picture")),
        false => Ok(()),
    }
}

/// Which rows of a plane to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lines {
    All,
    /// Every second one: those of the top field, or of the bottom field.
    Field(usize),
}

/// A plane, or one of its fields, to predict from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View<'a> {
    pub samples: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<u8> {
    pub fn view(&self, lines: Lines) -> View<'_> {
        match lines {
            Lines::All => View {
                samples: &self.samples,
                stride: self.width,
                width: self.width,
                height: self.height,
            },
            Lines::Field(parity) => View {
                samples: &self.samples[parity * self.width..],
                stride: 2 * self.width,
                width: self.width,
                height: self.height / 2,
            },
        }
    }
}

impl<'a> View<'a> {
    /// Gives a block that can lie anywhere, also partly or completely outside.
    /// There it has the samples at the edge. `room` is used for such blocks.
    #[inline(always)]
    pub fn block<'b, const N: usize>(
        &self,
        x: i32,
        y: i32,
        width: usize,
        height: usize,
        room: &'b mut [u8; N],
    ) -> (&'b [u8], usize)
    where
        'a: 'b,
    {
        let inside = x >= 0
            && y >= 0
            && x as usize + width <= self.width
            && y as usize + height <= self.height;
        if inside {
            let start = y as usize * self.stride + x as usize;
            return (&self.samples[start..], self.stride);
        }
        self.block_at_edge(x, y, width, height, room);
        (room, width)
    }

    #[cold]
    fn block_at_edge(&self, x: i32, y: i32, width: usize, height: usize, room: &mut [u8]) {
        for (row, y) in room.chunks_exact_mut(width).take(height).zip(y..) {
            let y = y.clamp(0, self.height as i32 - 1) as usize;
            let source = &self.samples[y * self.stride..][..self.width];
            for (sample, x) in row.iter_mut().zip(x..) {
                *sample = source[x.clamp(0, self.width as i32 - 1) as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_outside_repeat_the_edge() {
        let mut picture = Picture::new(16, 16, ChromaFormat::Yuv420, 3, 0u8).unwrap();
        let sizes: Vec<_> = picture.planes.iter().map(|p| (p.width, p.height)).collect();
        assert_eq!(sizes, [(16, 16), (8, 8), (8, 8)]);
        for (i, sample) in picture.planes[1].samples.iter_mut().enumerate() {
            *sample = i as u8;
        }
        let mut room = [0; 6];
        let view = picture.planes[1].view(Lines::All);
        assert_eq!(
            view.block(-1, 7, 3, 2, &mut room).0,
            [56, 56, 57, 56, 56, 57]
        );
        let (block, stride) = view.block(5, 6, 3, 2, &mut room);
        assert_eq!((block[0], block[stride + 2]), (53, 63));
        let view = picture.planes[1].view(Lines::Field(1));
        assert_eq!(view.block(7, 3, 2, 1, &mut room).0[..2], [63, 63]);
        assert!(Picture::new(1 << 20, 1 << 20, ChromaFormat::Yuv420, 3, 0u8).is_err());
    }
}
