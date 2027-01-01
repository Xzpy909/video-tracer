//! The inverse transform of EVC, a DCT with up to 64 values.

/// Cosines from 0 up to a quarter of a turn, in 64 steps. The first one is smaller, because it
/// is only used for the mean.
#[rustfmt::skip]
const COSINES: [i32; 65] = [
    64, 90, 90, 90, 90, 90, 90, 89, 89, 88, 88, 87, 87, 86, 85, 84, 84, 83, 82, 81, 80, 79, 78, 76,
    75, 74, 73, 71, 70, 69, 67, 66, 64, 62, 61, 59, 57, 56, 54, 52, 50, 48, 47, 45, 43, 41, 39, 37,
    35, 33, 30, 28, 26, 24, 22, 20, 18, 15, 13, 11, 9, 7, 4, 2, 0,
];

/// By frequency and then by place, for the first half of the places.
static DCT: [[i32; 32]; 64] = {
    let mut table = [[0; 32]; 64];
    let mut frequency = 0;
    while frequency < 64 {
        let mut place = 0;
        while place < 32 {
            // In units of a 128th of a half turn.
            let angle = (2 * place + 1) * frequency % 256;
            let angle = if angle > 128 { 256 - angle } else { angle };
            table[frequency][place] = match angle {
                0..65 => COSINES[angle],
                _ => -COSINES[128 - angle],
            };
            place += 1;
        }
        frequency += 1;
    }
    table
};

/// The values of a block without gaps between the rows.
pub type Block = [i16; 64 * 64];

/// Turns coefficients into differences. The width and the height are `1 << log`, and only
/// the first `used` columns and rows can have something in them.
pub fn inverse(block: &mut Block, logs: (u32, u32), used: (usize, usize), scale: i32, bits: u32) {
    let (width, height) = (1usize << logs.0, 1usize << logs.1);
    let shift = bits + (logs.0 + logs.1) / 2 - 9;
    let half = (1i64 << shift) >> 1;
    for row in block.chunks_exact_mut(width).take(used.1) {
        for value in &mut row[..used.0] {
            let product = i64::from(*value) * i64::from(scale);
            *value = ((product + half) >> shift).clamp(-32768, 32767) as i16;
        }
    }
    transform(block, (width, height), used, bits);
}

/// The same for coefficients that are scaled already.
pub fn transform(
    block: &mut Block,
    (width, height): (usize, usize),
    used: (usize, usize),
    bits: u32,
) {
    let rows = block.chunks_exact(width).take(used.1);
    let values = rows.flat_map(|row| &row[..used.0]);
    let sum: u64 = values.map(|value| u64::from(value.unsigned_abs())).sum();
    // With rows and columns swapped.
    let mut between = [0i32; 64 * 64];
    pass(&*block, &mut between, (width, height), used);
    let shift = 27 - bits;
    // No factor is larger than 90.
    if sum < ((1 << 31) - (1 << shift)) / (90 * 90) {
        pass_back::<i32>(&between, block, (height, width), (height, used.0), shift);
    } else {
        pass_back::<i64>(&between, block, (height, width), (height, used.0), shift);
    }
}

/// Transforms the columns.
fn pass(source: &Block, target: &mut [i32], (width, height): (usize, usize), used: (usize, usize)) {
    let step = 64 / height;
    for (column, target) in target.chunks_exact_mut(height).take(used.0).enumerate() {
        let mut parts = [[0i32; 32]; 2];
        for row in 0..used.1 {
            let value = i32::from(source[row * width + column]);
            if value != 0 {
                let factors = &DCT[row * step];
                for (sum, factor) in parts[row & 1][..height / 2].iter_mut().zip(factors) {
                    *sum += value * factor;
                }
            }
        }
        let [even, odd] = &parts;
        for place in 0..height / 2 {
            target[place] = even[place] + odd[place];
            target[height - 1 - place] = even[place] - odd[place];
        }
    }
}

/// A number for sums.
pub trait Number: Copy {
    fn new(value: i32) -> Self;
    fn add_product(&mut self, value: i32, factor: i32);
    /// Adds or subtracts another one, and rounds.
    fn join(self, other: Self, sign: i32, shift: u32) -> i16;
}

impl Number for i32 {
    #[inline(always)]
    fn new(value: i32) -> i32 {
        value
    }

    #[inline(always)]
    fn add_product(&mut self, value: i32, factor: i32) {
        *self += value * factor;
    }

    #[inline(always)]
    fn join(self, other: i32, sign: i32, shift: u32) -> i16 {
        ((self + sign * other + (1 << shift >> 1)) >> shift).clamp(-32768, 32767) as i16
    }
}

impl Number for i64 {
    #[inline(always)]
    fn new(value: i32) -> i64 {
        value.into()
    }

    #[inline(always)]
    fn add_product(&mut self, value: i32, factor: i32) {
        *self += i64::from(value) * i64::from(factor);
    }

    #[inline(always)]
    fn join(self, other: i64, sign: i32, shift: u32) -> i16 {
        let sum = self + i64::from(sign) * other + (1 << shift >> 1);
        (sum >> shift).clamp(-32768, 32767) as i16
    }
}

/// Transforms the rows, which are columns here.
pub fn pass_back<T: Number>(
    source: &[i32],
    target: &mut Block,
    (width, height): (usize, usize),
    used: (usize, usize),
    shift: u32,
) {
    let step = 64 / height;
    for (column, target) in target.chunks_exact_mut(height).take(used.0).enumerate() {
        let mut parts = [[T::new(0); 32]; 2];
        for row in 0..used.1 {
            let value = source[row * width + column];
            let factors = &DCT[row * step];
            for (sum, factor) in parts[row & 1][..height / 2].iter_mut().zip(factors) {
                sum.add_product(value, *factor);
            }
        }
        let [even, odd] = &parts;
        for place in 0..height / 2 {
            target[place] = even[place].join(odd[place], 1, shift);
            target[height - 1 - place] = even[place].join(odd[place], -1, shift);
        }
    }
}
