//! The inverse transforms: a DCT, a second one for the lowest frequencies of intra blocks, and a
//! wavelet for blocks with 64 rows or columns.

/// The first column of the DCT with 32 values.
const COSINES: [i32; 32] = [
    32, 45, 45, 45, 44, 44, 43, 43, 42, 41, 40, 39, 38, 36, 35, 34, 32, 30, 29, 27, 25, 23, 21, 19,
    17, 15, 13, 11, 9, 7, 4, 2,
];

/// The DCT with 32 values, by frequency and then by place.
const DCT: [[i32; 32]; 32] = {
    let mut table = [[32; 32]; 32];
    let mut frequency = 1;
    while frequency < 32 {
        let mut place = 0;
        while place < 32 {
            // In units of a 64th of a half turn.
            let angle = (2 * place + 1) * frequency % 128;
            let angle = if angle > 64 { 128 - angle } else { angle };
            table[frequency][place] = match angle {
                0..32 => COSINES[angle],
                32 => 0,
                _ => -COSINES[64 - angle],
            };
            place += 1;
        }
        frequency += 1;
    }
    table
};

/// The second transform, and the one that takes the place of the DCT in the smallest blocks.
pub const SECOND: [[i32; 4]; 4] = [
    [123, -35, -8, -3],
    [-32, -120, 30, 10],
    [14, 25, 123, -22],
    [8, 13, 19, 126],
];
pub const SMALLEST: [[i32; 4]; 4] = [
    [34, 58, 72, 81],
    [77, 69, -7, -75],
    [79, -33, -75, 58],
    [55, -84, 73, -28],
];

/// Room for the largest block.
pub type Block = [i32; 64 * 64];

/// The second transform of a block that is predicted from its neighbours.
#[derive(Debug, Clone, Copy)]
pub struct Second {
    /// How the block is predicted, and whether there are blocks above it and to the left.
    pub mode: u8,
    pub has_top: bool,
    pub has_left: bool,
}

/// The number of samples in a block, and how many of its columns and rows can have
/// coefficients that are not 0.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub width: usize,
    pub height: usize,
    pub used: (usize, usize),
}

/// Turns coefficients into differences. They come without gaps between the rows, and so do the
/// results.
pub fn inverse(block: &mut Block, shape: Shape, second: Option<Second>, bits: u32) {
    let Shape { width, height, .. } = shape;
    let mut used = shape.used;
    let limit = 1 << bits;
    if let Some(second) = second {
        if (width, height) == (4, 4) {
            down_4(block, 4, &SMALLEST, 5);
            across_4(block, 4, &SMALLEST, 22 - bits, limit);
            return;
        }
        // These have a wavelet instead.
        let stride = if width.max(height) == 64 {
            width / 2
        } else {
            width
        };
        if second.has_left && !matches!(second.mode, 3..=12) {
            across_4(block, stride, &SECOND, 7, 1 << 15);
        }
        if second.has_top && second.mode <= 23 {
            down_4(block, stride, &SECOND, 7);
        }
        used = (used.0.max(4), used.1.max(4));
    }
    let mut room = [0; 32 * 32];
    if width.max(height) < 64 {
        lines(block, width, height, used, &mut room, 5, 1 << 15);
        lines(
            &room,
            height,
            width,
            (height, used.0),
            block,
            20 - bits,
            limit,
        );
        return;
    }
    let (columns, rows) = (width / 2, height / 2);
    lines(block, columns, rows, used, &mut room, 5, 1 << 15);
    lines(
        &room,
        rows,
        columns,
        (rows, used.0),
        block,
        19 - bits,
        2 * limit,
    );
    // From the last row on, because each takes the place of two.
    for y in (0..rows).rev() {
        for x in 0..columns {
            let low = block[y * columns + x] >> 1;
            block[2 * y * width + x] = low;
        }
    }
    for y in (1..height).step_by(2) {
        let next = if y + 1 < height { y + 1 } else { y - 1 };
        for x in 0..columns {
            block[y * width + x] = (block[(y - 1) * width + x] + block[next * width + x]) >> 1;
        }
    }
    for row in block.chunks_exact_mut(width).take(height) {
        for x in (0..columns).rev() {
            row[2 * x] = row[x];
        }
        for x in (1..width).step_by(2) {
            let next = if x + 1 < width { x + 1 } else { x - 1 };
            row[x] = (row[x - 1] + row[next]) >> 1;
        }
    }
}

/// Does `count` transforms with `size` values side by side. The results have rows and columns
/// swapped. Only as many values and transforms as `used` can have something in them.
fn lines(
    source: &[i32],
    count: usize,
    size: usize,
    used: (usize, usize),
    target: &mut [i32],
    shift: u32,
    limit: i32,
) {
    // Shorter transforms have the same values at these frequencies.
    let step = 32 / size;
    let active = used.0.min(count);
    target[..count * size].fill(0);
    for place in 0..size / 2 {
        // Even and odd frequencies.
        let mut sums = [[0i32; 32]; 2];
        for (frequency, row) in source.chunks_exact(count).take(used.1).enumerate() {
            let factor = DCT[frequency * step][place];
            for (sum, &value) in sums[frequency & 1][..active].iter_mut().zip(row) {
                *sum += factor * value;
            }
        }
        let [even, odd] = &sums;
        let half = 1 << (shift - 1);
        for (line, (even, odd)) in even.iter().zip(odd).take(active).enumerate() {
            let round = |value: i32| ((value + half) >> shift).clamp(-limit, limit - 1);
            target[line * size + place] = round(even + odd);
            target[line * size + size - 1 - place] = round(even - odd);
        }
    }
}

pub fn down_4(block: &mut [i32], stride: usize, factors: &[[i32; 4]; 4], shift: u32) {
    for x in 0..4 {
        let column: [i32; 4] = std::array::from_fn(|y| block[y * stride + x]);
        for y in 0..4 {
            let sum: i32 = (0..4).map(|k| factors[k][y] * column[k]).sum();
            let value = (sum + (1 << (shift - 1))) >> shift;
            block[y * stride + x] = value.clamp(-32768, 32767);
        }
    }
}

pub fn across_4(block: &mut [i32], stride: usize, factors: &[[i32; 4]; 4], shift: u32, limit: i32) {
    for row in block.chunks_exact_mut(stride).take(4) {
        let old: [i32; 4] = std::array::from_fn(|x| row[x]);
        for (x, value) in row[..4].iter_mut().enumerate() {
            let sum: i32 = (0..4).map(|k| factors[k][x] * old[k]).sum();
            *value = ((sum + (1 << (shift - 1))) >> shift).clamp(-limit, limit - 1);
        }
    }
}
