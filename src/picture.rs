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
    /// 4:4:0: as many as luma in each row, in half as many rows.
    Yuv440,
    /// 4:1:1: a quarter as many as luma in each row, in as many rows.
    Yuv411,
    /// 4:1:0: a quarter as many as luma in each row, in a quarter as many rows.
    Yuv410,
    /// There is no color, and so there are no planes for Cb and Cr. Samples as the sensor of a
    /// camera sees them are like that too: [`Frame::sensor`](crate::Frame::sensor).
    Gray,
}

impl ChromaFormat {
    /// How much smaller than luma a plane is in each direction, as powers of
    /// two.
    pub(crate) fn shifts(self, plane: usize) -> (usize, usize) {
        match (plane, self) {
            (0 | 3, _) | (_, ChromaFormat::Yuv444 | ChromaFormat::Gray) => (0, 0),
            (_, ChromaFormat::Yuv422) => (1, 0),
            (_, ChromaFormat::Yuv420) => (1, 1),
            (_, ChromaFormat::Yuv440) => (0, 1),
            (_, ChromaFormat::Yuv411) => (2, 0),
            (_, ChromaFormat::Yuv410) => (2, 2),
        }
    }

    /// Finds the format for the [`shifts`](Self::shifts) of Cb and Cr.
    pub(crate) fn from_shifts(x: usize, y: usize) -> Option<ChromaFormat> {
        Some(match (x, y) {
            (0, 0) => ChromaFormat::Yuv444,
            (1, 0) => ChromaFormat::Yuv422,
            (1, 1) => ChromaFormat::Yuv420,
            (0, 1) => ChromaFormat::Yuv440,
            (2, 0) => ChromaFormat::Yuv411,
            (2, 2) => ChromaFormat::Yuv410,
            _ => return None,
        })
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
        Ok(Picture::with_planes(chroma, planes, value, |x, y| {
            (width >> x, height >> y)
        }))
    }

    /// The same without anything that is not shown. If the size is odd, Cb and Cr have
    /// samples for the last column and row too.
    pub fn tight(
        width: usize,
        height: usize,
        chroma: ChromaFormat,
        planes: usize,
        value: S,
    ) -> Result<Picture<S>> {
        check_size(width, height)?;
        Ok(Picture::with_planes(chroma, planes, value, |x, y| {
            (width.div_ceil(1 << x), height.div_ceil(1 << y))
        }))
    }

    /// The same with samples from somewhere else.
    pub fn from_planes(
        (width, height): (usize, usize),
        chroma: ChromaFormat,
        planes: &[&[S]],
    ) -> Result<Picture<S>> {
        check_size(width, height)?;
        let count = if chroma == ChromaFormat::Gray { 1 } else { 3 };
        let copy = |(number, samples): (usize, &&[S])| {
            let (x, y) = chroma.shifts(number);
            let (width, height) = (width.div_ceil(1 << x), height.div_ceil(1 << y));
            (samples.len() == width * height).then(|| Plane {
                samples: samples.to_vec(),
                width,
                height,
            })
        };
        let planes: Option<Vec<_>> = planes.iter().enumerate().map(copy).collect();
        match planes.filter(|planes| planes.len() == count) {
            Some(planes) => Ok(Picture { chroma, planes }),
            None => Err(Error::Invalid("the number of samples")),
        }
    }

    /// `size` gets the [`shifts`](ChromaFormat::shifts) of a plane.
    fn with_planes(
        chroma: ChromaFormat,
        planes: usize,
        value: S,
        size: impl Fn(usize, usize) -> (usize, usize),
    ) -> Picture<S> {
        let plane = |index| {
            let (x, y) = chroma.shifts(index);
            let (width, height) = size(x, y);
            Plane {
                samples: vec![value; width * height],
                width,
                height,
            }
        };
        Picture {
            chroma,
            planes: (0..planes).map(plane).collect(),
        }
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
    /// Those of one field too, but above and below the picture there are those at
    /// the edge of the whole frame, so they can come from the other field.
    FieldInFrame(usize),
    /// All too, but above and below the picture there are the first and the last
    /// row of each field in turn.
    Interleaved,
}

/// A plane, or one of its fields, to predict from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View<'a> {
    /// All samples of the plane.
    pub samples: &'a [u8],
    /// Where the first row starts.
    first: usize,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
    edges: Edges,
}

/// Where samples above and below a [`View`] come from.
#[derive(Debug, Clone, Copy)]
enum Edges {
    /// From its own first and last row.
    Own,
    /// From a frame of this height, where it is one of the fields.
    Frame(usize),
    /// From its first two and last two rows.
    Fields,
}

impl Plane<u8> {
    pub fn view(&self, lines: Lines) -> View<'_> {
        let (first, step) = match lines {
            Lines::All | Lines::Interleaved => (0, 1),
            Lines::Field(parity) | Lines::FieldInFrame(parity) => (parity * self.width, 2),
        };
        View {
            samples: &self.samples,
            first,
            stride: step * self.width,
            width: self.width,
            height: self.height / step,
            edges: match lines {
                Lines::All | Lines::Field(_) => Edges::Own,
                Lines::FieldInFrame(_) => Edges::Frame(self.height),
                Lines::Interleaved => Edges::Fields,
            },
        }
    }
}

impl<'a> View<'a> {
    /// Leaves out what is to the right of a width, and below a height in rows of
    /// the frame.
    pub fn limit(mut self, width: usize, height: usize) -> View<'a> {
        // There is always something at the edge, even in pictures without a whole row.
        let (width, height) = (width.max(1), height.max(1));
        self.width = self.width.min(width);
        match &mut self.edges {
            Edges::Frame(frame_height) => {
                *frame_height = height.min(*frame_height);
                self.height = *frame_height / 2;
            }
            Edges::Own | Edges::Fields => self.height = self.height.min(height),
        }
        self
    }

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
            let start = self.first + y as usize * self.stride + x as usize;
            return (&self.samples[start..], self.stride);
        }
        self.block_at_edge(x, y, width, height, room);
        (room, width)
    }

    #[cold]
    fn block_at_edge(&self, x: i32, y: i32, width: usize, height: usize, room: &mut [u8]) {
        for (row, y) in room.chunks_exact_mut(width).take(height).zip(y..) {
            let start = match self.edges {
                Edges::Frame(height) => {
                    let stride = self.stride / 2;
                    let y = 2 * y + (self.first / stride) as i32;
                    y.clamp(0, height as i32 - 1) as usize * stride
                }
                Edges::Own => {
                    self.first + y.clamp(0, self.height as i32 - 1) as usize * self.stride
                }
                Edges::Fields => {
                    let last = self.height as i32 / 2 - 1;
                    let y = 2 * (y >> 1).clamp(0, last.max(0)) + (y & 1);
                    y as usize * self.stride
                }
            };
            let source = &self.samples[start..][..self.width];
            for (sample, x) in row.iter_mut().zip(x..) {
                *sample = source[x.clamp(0, self.width as i32 - 1) as usize];
            }
        }
    }
}

/// A sample with one or two bytes, for code that works with both.
pub(crate) trait Sample: Copy {
    fn from_word(value: u16) -> Self;
    fn to_word(self) -> u16;
}

impl Sample for u8 {
    #[inline(always)]
    fn from_word(value: u16) -> u8 {
        value as u8
    }

    #[inline(always)]
    fn to_word(self) -> u16 {
        self.into()
    }
}

impl Sample for u16 {
    #[inline(always)]
    fn from_word(value: u16) -> u16 {
        value
    }

    #[inline(always)]
    fn to_word(self) -> u16 {
        self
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
        let view = picture.planes[1].view(Lines::FieldInFrame(0));
        assert_eq!(view.block(0, 3, 1, 2, &mut room).0[..2], [48, 56]);
        assert_eq!(
            view.limit(3, 5).block(2, 2, 2, 2, &mut room).0[..4],
            [34; 4]
        );
        let view = picture.planes[1].view(Lines::Interleaved);
        assert_eq!(view.block(0, -3, 1, 6, &mut room).0, [8, 0, 8, 0, 8, 16]);
        assert!(Picture::new(1 << 20, 1 << 20, ChromaFormat::Yuv420, 3, 0u8).is_err());
    }
}
