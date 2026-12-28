//! Reads the rows of samples and undoes the prediction.

use crate::bits::BitReader;
use crate::picture::Sample;

use super::codes::Codes;
use super::{Layout, Prediction, Setup};

/// A plane that is filled from the top to the bottom.
pub struct Rows<'a, S> {
    samples: &'a mut [S],
    stride: usize,
    /// How much of the plane is stored.
    width: usize,
    height: usize,
    /// How far away the row is that the next one depends on.
    distance: usize,
    /// The largest value of a sample.
    most: u32,
    /// The last sample, or for `Prediction::Plane` its difference to the one above.
    left: u32,
    /// The sample above that.
    left_above: u32,
}

impl<'a, S: Sample> Rows<'a, S> {
    pub fn new(
        samples: &'a mut [S],
        stride: usize,
        (width, height): (usize, usize),
        setup: &Setup,
    ) -> Rows<'a, S> {
        Rows {
            samples,
            stride,
            width,
            height,
            distance: 1 + usize::from(setup.interlaced),
            most: (1 << setup.bit_depth) - 1,
            left: 0,
            left_above: 0,
        }
    }

    /// Stores the very first sample as it is.
    fn start(&mut self, value: u32) {
        if let Some(first) = self.samples.first_mut() {
            *first = S::from_word(value as u16);
        }
        self.left = value;
    }

    /// Samples from `x` on that depend on those to the left, and with `add_above` also on
    /// those above.
    fn put_left(&mut self, x: usize, y: usize, differences: &[u16], add_above: bool) {
        if y >= self.height {
            return;
        }
        let start = y * self.stride + x;
        let (before, row) = self.samples.split_at_mut(start);
        let mut left = self.left;
        for (sample, &difference) in row.iter_mut().zip(differences) {
            left = left.wrapping_add(difference.into()) & self.most;
            *sample = S::from_word(left as u16);
        }
        self.left = left;
        if add_above && y >= self.distance {
            let above = &before[start - self.distance * self.stride..];
            for (sample, above) in row.iter_mut().zip(above).take(differences.len()) {
                let sum = u32::from(sample.to_word()) + u32::from(above.to_word());
                *sample = S::from_word((sum & self.most) as u16);
            }
        }
    }

    /// Samples that depend on what is in the middle of three others.
    fn put_median(&mut self, x: usize, y: usize, differences: &[u16]) {
        if y >= self.height || y < self.distance {
            return;
        }
        let start = y * self.stride + x;
        let (before, row) = self.samples.split_at_mut(start);
        let above = &before[start - self.distance * self.stride..];
        let (mut left, mut left_above) = (self.left, self.left_above);
        for ((sample, above), &difference) in row.iter_mut().zip(above).zip(differences) {
            let above = u32::from(above.to_word());
            let plane = left.wrapping_add(above).wrapping_sub(left_above) & self.most;
            let (low, high) = (left.min(above), left.max(above));
            let middle = plane.clamp(low, high);
            left = middle.wrapping_add(difference.into()) & self.most;
            left_above = above;
            *sample = S::from_word(left as u16);
        }
        (self.left, self.left_above) = (left, left_above);
    }

    fn put(&mut self, y: usize, differences: &[u16], prediction: Prediction) {
        match prediction {
            Prediction::Median => self.put_median(0, y, differences),
            _ => self.put_left(0, y, differences, prediction == Prediction::Plane),
        }
    }

    /// Repeats the last column and the last row where nothing is stored.
    pub fn fill_edges(&mut self) {
        if self.width < self.stride && self.width > 0 {
            for row in self.samples.chunks_exact_mut(self.stride) {
                let last = row[self.width - 1];
                row[self.width..].fill(last);
            }
        }
        let end = self.height * self.stride;
        if self.height > 0 && self.samples.len() > end {
            self.samples.copy_within(end - self.stride..end, end);
        }
    }

    /// Puts the last row first.
    pub fn turn_over(&mut self) {
        let mut rows = self.samples.chunks_exact_mut(self.stride);
        while let (Some(first), Some(last)) = (rows.next(), rows.next_back()) {
            first.swap_with_slice(last);
        }
    }
}

/// Reads the differences for one plane that is stored on its own.
pub fn read_plane<S: Sample>(
    setup: &Setup,
    codes: &Codes,
    bits: &mut BitReader,
    plane: &mut Rows<S>,
) {
    let mut differences = vec![0; plane.width];
    for y in 0..plane.height {
        if bits.left() == 0 {
            // Fails later.
            bits.skip(1);
            break;
        }
        for difference in &mut differences {
            *difference = codes.read(bits);
            if setup.bit_depth > 14 {
                *difference = *difference << 2 | bits.take(2) as u16;
            }
        }
        if y >= plane.distance {
            if y == plane.distance {
                // FFmpeg takes only the lower byte, both when it writes and reads files.
                plane.left_above = u32::from(plane.samples[0].to_word()) & 0xff;
            }
            plane.put(y, &differences, setup.prediction);
        } else {
            plane.put(y, &differences, Prediction::Left);
        }
    }
}

/// Reads rows where all colors of a pixel are together. The first one is the last of the
/// picture.
pub fn read_rgb<S: Sample>(
    setup: &Setup,
    codes: &[Codes],
    bits: &mut BitReader,
    planes: &mut [Rows<S>],
    height: usize,
) {
    let width = planes[0].width;
    // The first pixel is stored as it is, with nothing at the end if there is no alpha.
    let has_alpha = setup.layout == Layout::Rgb { has_alpha: true };
    let mut first = [0; 4].map(|_| bits.take(8));
    if has_alpha {
        first.rotate_left(1);
    }
    let [red, green, blue, alpha] = first;
    for (plane, value) in planes.iter_mut().zip([green, blue, red, alpha]) {
        plane.start(value);
    }
    let mut differences = [0; 4].map(|_| vec![0u16; width]);
    let [greens, blues, reds, alphas] = &mut differences;
    for y in 0..height {
        if bits.left() == 0 {
            bits.skip(1);
            break;
        }
        let x = usize::from(y == 0);
        for i in x..width {
            if setup.is_relative {
                greens[i] = codes[1].read(bits);
                blues[i] = codes[0].read(bits) + greens[i];
                reds[i] = codes[2].read(bits) + greens[i];
            } else {
                blues[i] = codes[0].read(bits);
                greens[i] = codes[1].read(bits);
                reds[i] = codes[2].read(bits);
            }
            if has_alpha {
                alphas[i] = codes[2].read(bits);
            }
        }
        let add_above = setup.prediction == Prediction::Plane;
        let all = [&greens, &blues, &reds, &alphas];
        for (plane, differences) in planes.iter_mut().zip(all) {
            plane.put_left(x, y, &differences[x..], add_above);
        }
    }
}

/// The differences for a row of luma and one of each kind of chroma.
struct Differences<'a, 'b> {
    codes: &'a [Codes],
    bits: &'a mut BitReader<'b>,
    luma: Vec<u16>,
    chroma: [Vec<u16>; 2],
}

impl Differences<'_, '_> {
    /// Takes the differences for so many samples of luma, and half as many of chroma.
    fn read(&mut self, count: usize) {
        for (i, pair) in self.luma[..count]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .enumerate()
        {
            pair[0] = self.codes[0].read(self.bits);
            self.chroma[0][i] = self.codes[1].read(self.bits);
            pair[1] = self.codes[0].read(self.bits);
            self.chroma[1][i] = self.codes[2].read(self.bits);
        }
    }

    fn read_luma(&mut self) {
        for difference in &mut self.luma {
            *difference = self.codes[0].read(self.bits);
        }
    }

    /// Whether there is nothing left. Checking the bits at the end fails then.
    fn is_at_end(&mut self) -> bool {
        let is_at_end = self.bits.left() == 0;
        self.bits.skip(is_at_end.into());
        is_at_end
    }
}

/// Reads rows where chroma is between the samples of luma.
pub fn read_yuv<S: Sample>(
    setup: &Setup,
    codes: &[Codes],
    bits: &mut BitReader,
    [luma, cb, cr]: [&mut Rows<S>; 3],
    (width, height): (usize, usize),
) {
    // The first samples are stored as they are.
    let [v, second, u, first] = [0; 4].map(|_| bits.take(8));
    luma.start(first);
    cb.start(u);
    cr.start(v);
    luma.samples[1] = S::from_word(second as u16);
    luma.left = second;

    let half = width / 2;
    let prediction = setup.prediction;
    let is_median = prediction == Prediction::Median;
    let has_extra_luma = setup.layout == Layout::Yuv420;
    let mut row = Differences {
        codes,
        bits,
        luma: vec![0; width],
        chroma: [vec![0; half], vec![0; half]],
    };
    row.read(width - 2);
    luma.put_left(2, 0, &row.luma[..width - 2], false);
    cb.put_left(1, 0, &row.chroma[0][..half - 1], false);
    cr.put_left(1, 0, &row.chroma[1][..half - 1], false);

    // The rows of luma and chroma.
    let (mut y, mut chroma_y) = (1, 1);
    if is_median {
        if setup.interlaced && y < height {
            row.read(width);
            luma.put_left(0, 1, &row.luma, false);
            cb.put_left(0, 1, &row.chroma[0], false);
            cr.put_left(0, 1, &row.chroma[1], false);
            (y, chroma_y) = (2, 2);
        }
        if y < height {
            // This row starts like the ones before.
            row.read(4);
            luma.put_left(0, y, &row.luma[..4], false);
            cb.put_left(0, y, &row.chroma[0][..2], false);
            cr.put_left(0, y, &row.chroma[1][..2], false);
            luma.left_above = luma.samples[3].to_word().into();
            cb.left_above = cb.samples[1].to_word().into();
            cr.left_above = cr.samples[1].to_word().into();
            row.read(width - 4);
            luma.put_median(4, y, &row.luma[..width - 4]);
            cb.put_median(2, y, &row.chroma[0][..half - 2]);
            cr.put_median(2, y, &row.chroma[1][..half - 2]);
            (y, chroma_y) = (y + 1, chroma_y + 1);
        }
    }
    while y < height && !row.is_at_end() {
        // The first rows can have less luma than usual, and then more follows here.
        let extra = match (has_extra_luma, is_median) {
            (false, _) => y..y,
            (true, true) => y..2 * chroma_y,
            (true, false) => y..y + 1,
        };
        for own in extra {
            if own < height {
                row.read_luma();
                luma.put(own, &row.luma, prediction);
            }
            y = own + 1;
        }
        if y >= height {
            break;
        }
        row.read(width);
        // What counts here is the row of chroma, also for luma.
        let is_late = is_median || chroma_y >= luma.distance;
        let luma_prediction = match is_late {
            true => prediction,
            false => Prediction::Left,
        };
        luma.put(y, &row.luma, luma_prediction);
        cb.put(chroma_y, &row.chroma[0], prediction);
        cr.put(chroma_y, &row.chroma[1], prediction);
        (y, chroma_y) = (y + 1, chroma_y + 1);
    }
}
