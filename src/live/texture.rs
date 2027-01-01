//! Textures. They consist of blocks of 4x4 pixels, which all have the same number of bytes. A
//! block has two colors or shades, and each pixel chooses one of these or something in between.

use crate::parallel;
use crate::picture::Plane;

/// What a texture has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Red, green and blue (BC1, DXT1).
    Color,
    /// The same with transparency (BC3, DXT5).
    Transparent,
    /// The colors here are already multiplied with how opaque they are (DXT4). This is undone.
    Multiplied,
    /// Luma is stored as the transparency, and the differences in color as red and green. Blue
    /// tells how much smaller these are (YCoCg-DXT5).
    Scaled,
    /// A single plane (BC4, RGTC1).
    Single,
    /// One of two planes that are next to each other in the blocks (BC5, RGTC2).
    First,
    Second,
}

impl Kind {
    /// How many bytes a block has.
    pub fn size(self) -> usize {
        match self {
            Kind::Color | Kind::Single => 8,
            _ => 16,
        }
    }

    /// How many planes the texture fills.
    fn planes(self) -> usize {
        match self {
            Kind::Color | Kind::Scaled => 3,
            Kind::Transparent | Kind::Multiplied => 4,
            _ => 1,
        }
    }
}

/// Turns a number with few bits into one with eight.
fn widen(value: u16, bits: u32) -> i32 {
    let value = i32::from(value) * 255 + (1 << (bits - 1));
    ((value >> bits) + value) >> bits
}

/// Red, green and blue of all pixels. Textures with transparency do not have the `is_simple` form.
pub fn read_colors(block: &[u8; 8], is_simple: bool) -> [[i32; 3]; 16] {
    let [a, b, c, d, rest @ ..] = *block;
    let ends = [u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])];
    let [first, second] = ends.map(|color| {
        [
            widen(color >> 11, 5),
            widen(color >> 5 & 63, 6),
            widen(color & 31, 5),
        ]
    });
    let mix = |a: i32, b: i32| {
        std::array::from_fn(|index| (a * first[index] + b * second[index]) / (a + b))
    };
    let colors = match is_simple && ends[0] <= ends[1] {
        true => [first, second, mix(1, 1), [0; 3]],
        false => [first, second, mix(2, 1), mix(1, 2)],
    };
    let codes = u32::from_le_bytes(rest);
    std::array::from_fn(|index| colors[(codes >> (2 * index) & 3) as usize])
}

/// The shades of all pixels.
fn read_shades(block: &[u8; 8]) -> [u8; 16] {
    let [first, second, ..] = block.map(i32::from);
    let mix = |index: i32, parts| ((parts + 1 - index) * first + (index - 1) * second) / parts;
    let shades = std::array::from_fn(|index| match index as i32 {
        0 => block[0],
        1 => block[1],
        index if first > second => mix(index, 7) as u8,
        6 => 0,
        7 => 255,
        index => mix(index, 5) as u8,
    });
    let shades: [u8; 8] = shades;
    let codes = u64::from_le_bytes(*block) >> 16;
    std::array::from_fn(|index| shades[(codes >> (3 * index) & 7) as usize])
}

/// Decodes a block to green, blue and red, and how opaque it is. A single plane is in the first
/// one of these.
fn read_block(kind: Kind, block: &[u8]) -> [[u8; 16]; 4] {
    let (parts, _) = block.as_chunks::<8>();
    let mut planes = [[0; 16]; 4];
    let colors = match kind {
        Kind::Single | Kind::First => {
            planes[0] = read_shades(&parts[0]);
            return planes;
        }
        Kind::Second => {
            planes[0] = read_shades(&parts[1]);
            return planes;
        }
        Kind::Color => read_colors(&parts[0], true),
        _ => {
            planes[3] = read_shades(&parts[0]);
            read_colors(&parts[1], false)
        }
    };
    for (index, color) in colors.into_iter().enumerate() {
        let opaque = i32::from(planes[3][index]);
        let [red, green, blue] = match kind {
            Kind::Multiplied if opaque > 0 => color.map(|value| (value * 255 / opaque).min(255)),
            Kind::Scaled => {
                let scale = (color[2] >> 3) + 1;
                let orange = (color[0] - 128) / scale;
                let green = (color[1] - 128) / scale;
                [
                    opaque + orange - green,
                    opaque + green,
                    opaque - orange - green,
                ]
                .map(|value| value.clamp(0, 255))
            }
            _ => color,
        };
        planes[0][index] = green as u8;
        planes[1][index] = blue as u8;
        planes[2][index] = red as u8;
    }
    planes
}

/// Decodes a texture into as many planes as it has. They can be larger than the texture.
pub fn decode(threads: usize, kind: Kind, data: &[u8], planes: &mut [Plane<u8>]) {
    let (width, height) = (planes[0].width, planes[0].height);
    let across = width / 4;
    let mut planes: Vec<_> = planes[..kind.planes()]
        .iter_mut()
        .map(|plane| plane.samples.chunks_mut(4 * width))
        .collect();
    let rows = data.chunks(across * kind.size()).take(height / 4);
    let rows = rows.map(|row| {
        let planes = planes.iter_mut().map(|rows| rows.next().unwrap());
        (row, planes.collect::<Vec<_>>())
    });
    parallel::for_each(threads, rows.collect(), |(row, mut planes)| {
        for (x, block) in row.chunks_exact(kind.size()).enumerate() {
            let samples = read_block(kind, block);
            for (plane, samples) in planes.iter_mut().zip(&samples) {
                for (row, samples) in plane.chunks_mut(width).zip(samples.as_chunks::<4>().0) {
                    row[4 * x..][..4].copy_from_slice(samples);
                }
            }
        }
    });
}
