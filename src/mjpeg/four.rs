//! Images with four components: ink in the colors cyan, magenta, yellow and black, for printers.
//! Files by Adobe's programs have it the other way around, so that 0 is the most ink, and others
//! are not known. So the first three are red, green and blue before black is added.

use std::sync::Arc;

use crate::frame::{FrameInfo, Samples};
use crate::picture::{ChromaFormat, Picture, Plane, Sample};

/// Makes an image with three components, which are red, green and blue, or Y, Cb and Cr.
pub(super) fn mix(samples: &Samples, is_rgb: bool, info: &mut FrameInfo) -> Samples {
    if is_rgb {
        info.color.matrix = 0;
    }
    let most = (1 << info.bit_depth) - 1;
    let size = (info.width, info.height);
    match samples {
        Samples::Bytes(picture) => {
            Samples::Bytes(Arc::new(mix_planes(picture, size, is_rgb, most)))
        }
        Samples::Words(picture) => {
            Samples::Words(Arc::new(mix_planes(picture, size, is_rgb, most)))
        }
    }
}

fn mix_planes<S: Sample>(
    picture: &Picture<S>,
    size: (usize, usize),
    is_rgb: bool,
    most: i32,
) -> Picture<S> {
    let black = &picture.planes[3];
    let plane = |index: usize| {
        let (x, y) = picture.chroma.shifts(index);
        let visible = (size.0.div_ceil(1 << x), size.1.div_ceil(1 << y));
        let mut plane = enlarge(&picture.planes[index], (x, y), visible, black);
        // Gray is in the middle for Cb and Cr. For the others, the samples are like light, but Y
        // is stored the other way around.
        let (sign, zero) = match (is_rgb, index) {
            (true, _) => (1, 0),
            (false, 0) => (-1, most),
            (false, _) => (-1, (most + 1) / 2),
        };
        let gray = if is_rgb || index == 0 { 0 } else { zero };
        for (sample, black) in plane.samples.iter_mut().zip(&black.samples) {
            let value = sign * (i32::from(sample.to_word()) - zero) * i32::from(black.to_word());
            let value = (value + most / 2).div_euclid(most) + gray;
            *sample = S::from_word(value.clamp(0, most) as u16);
        }
        plane
    };
    let order = if is_rgb { [1, 2, 0] } else { [0, 1, 2] };
    Picture {
        chroma: ChromaFormat::Yuv444,
        planes: order.map(plane).into(),
    }
}

/// Makes a plane as large as another one. New samples are between those next to them, if these are
/// in the picture.
fn enlarge<S: Sample>(
    plane: &Plane<S>,
    (x, y): (usize, usize),
    (columns, rows): (usize, usize),
    size: &Plane<S>,
) -> Plane<S> {
    let between = |line: &dyn Fn(usize) -> S, count: usize, at: usize, shift: usize| {
        let first = (at >> shift).min(count - 1);
        let second = (first + 1).min(count - 1);
        let part = at as u32 & ((1 << shift) - 1);
        let [first, second] = [first, second].map(|at| u32::from(line(at).to_word()));
        S::from_word(((first * ((1 << shift) - part) + second * part) >> shift) as u16)
    };
    let mut wide = Vec::with_capacity(size.width * plane.height);
    for row in plane.samples.chunks_exact(plane.width) {
        wide.extend((0..size.width).map(|at| between(&|at| row[at], columns, at, x)));
    }
    let mut samples = Vec::with_capacity(size.width * size.height);
    for row in 0..size.height {
        samples.extend(
            (0..size.width)
                .map(|column| between(&|at| wide[at * size.width + column], rows, row, y)),
        );
    }
    Plane {
        samples,
        width: size.width,
        height: size.height,
    }
}
