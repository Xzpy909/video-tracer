//! Takes noise out of a block right after it is decoded, with a small Hadamard transform.

/// Smaller sums become these. Each table is for eight more in the quantizer.
#[rustfmt::skip]
const SMALLER: [[u8; 16]; 5] = [
    [0, 0, 2, 6, 10, 14, 19, 23, 28, 32, 36, 41, 45, 49, 53, 57],
    [0, 0, 5, 12, 20, 29, 38, 47, 56, 65, 73, 82, 90, 98, 107, 115],
    [0, 0, 1, 4, 9, 16, 24, 32, 41, 50, 59, 68, 77, 86, 94, 103],
    [0, 0, 3, 9, 19, 32, 47, 64, 81, 99, 117, 135, 154, 179, 205, 230],
    [0, 0, 0, 2, 6, 11, 18, 27, 38, 51, 64, 96, 128, 160, 192, 224],
];
/// The limit for them as a power of two.
const LIMITS: [u32; 5] = [6, 7, 7, 8, 8];

/// Blocks with one sample more on each side.
pub const MOST: usize = (64 + 2) * (64 + 2);

/// The quantizer that the filter of a block uses, if it has one.
pub fn strength(width: usize, height: usize, is_intra: bool, quantizer: i32) -> Option<i32> {
    let least = width.min(height);
    if quantizer <= 17 || width * height < 64 || width.max(height) > 64 {
        return None;
    }
    match (is_intra, least) {
        (false, 32..) => None,
        (true, 32..) if width == height => Some(quantizer - 8),
        _ => Some(quantizer),
    }
}

/// Filters a block. Its rows have `width` samples, with one on each side that is not part of it.
pub fn reduce(block: &mut [u16], width: usize, quantizer: i32, bits: u32) {
    let number = ((quantizer - 16) >> 3).clamp(0, 4) as usize;
    let (table, log) = (&SMALLER[number], LIMITS[number]);
    let shift = log - 4;
    let limit = (1 << log) - (1 << shift);
    let lower = |value: i32| {
        let size = value.abs();
        if size >= limit {
            return value;
        }
        let size = (size + ((1 << shift) >> 1)) & limit;
        i32::from(table[(size >> shift) as usize]) * value.signum()
    };
    let most = (1 << bits) - 1;
    let mut sums = [0; MOST];
    let height = block.len() / width;
    for row in 0..height - 1 {
        for at in row * width..(row + 1) * width - 1 {
            let [a, b, c, d] = [at, at + 1, at + width, at + width + 1].map(|at| block[at].into());
            let [a, b, c, d]: [i32; 4] = [a, b, c, d];
            let whole = a + b + c + d;
            let across = lower(a + c - b - d);
            let down = lower(a - c + b - d);
            let both = lower(a - c - b + d);
            sums[at] += (whole + down + across + both) >> 2;
            sums[at + 1] += (whole + down - across - both) >> 2;
            sums[at + width] += (whole - down + across - both) >> 2;
            sums[at + width + 1] += (whole - down - across + both) >> 2;
            block[at] = ((sums[at] + 2) >> 2).clamp(0, most) as u16;
        }
    }
}
