//! Reads the coefficients of a block.

use std::sync::LazyLock;

use super::models;
use crate::error::{Error, Result};
use crate::evc::arithmetic::Arithmetic;
use crate::evc::transform::Block;

/// The order of the coefficients in blocks of one size.
struct Scan {
    places: Vec<(u8, u8)>,
    /// The number of each place, by rows.
    numbers: Vec<u16>,
}

/// For 2 to 64 columns and then for 2 to 64 rows.
static SCANS: LazyLock<Vec<Scan>> = LazyLock::new(|| {
    let sizes = (0..36).map(|number| (2 << (number / 6), 2 << (number % 6)));
    sizes.map(|(width, height)| zigzag(width, height)).collect()
});

fn zigzag(width: usize, height: usize) -> Scan {
    let mut places = Vec::new();
    let mut numbers = vec![0; width * height];
    for diagonal in 0..width + height - 1 {
        let first = (diagonal + 1).saturating_sub(width);
        let rows = first..height.min(diagonal + 1);
        let mut add = |y: usize| {
            numbers[y * width + diagonal - y] = places.len() as u16;
            places.push(((diagonal - y) as u8, y as u8));
        };
        // Up on even diagonals, and down on odd ones.
        match diagonal % 2 {
            0 => rows.rev().for_each(&mut add),
            _ => rows.for_each(&mut add),
        }
    }
    Scan { places, numbers }
}

/// How a block is coded.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    /// The size as powers of two.
    pub logs: (u32, u32),
    pub is_chroma: bool,
    /// Whether the models depend on what is around.
    pub has_start: bool,
}

impl Shape {
    fn scan(&self) -> &'static Scan {
        &SCANS[(self.logs.0 as usize - 1) * 6 + self.logs.1 as usize - 1]
    }
}

/// Reads how many zeros come before each coefficient, and its value. Returns how many columns and
/// rows are used.
pub fn read_runs(
    coder: &mut Arithmetic,
    block: &mut Block,
    shape: Shape,
) -> Result<(usize, usize)> {
    let scan = &shape.scan().places;
    let chroma = usize::from(shape.is_chroma);
    let mut used = (0, 0);
    let (mut at, mut last) = (0, 6);
    loop {
        let more = match shape.has_start {
            true => 2 * last.min(6) - 2 + 12 * chroma,
            false => 2 * chroma,
        };
        at += coder.count(models::RUNS + more, (scan.len() - 1 - at) as u32)? as usize;
        let (x, y) = scan[at];
        let (x, y) = (usize::from(x), usize::from(y));
        last = 1 + coder.count(models::LEVELS + more, 32766)? as usize;
        let level = last as i16;
        block[y << shape.logs.0 | x] = if coder.even_bit() { -level } else { level };
        used = (used.0.max(x + 1), used.1.max(y + 1));
        at += 1;
        if at == scan.len() || coder.bit(models::LAST + chroma) {
            return Ok(used);
        }
    }
}

/// How many coefficients share their signs, and how many of them have bits with models.
const GROUP: usize = 16;
const MODELED: usize = 8;

/// Reads where the last coefficient is, and the others back to the first one. Returns how many
/// columns and rows are used.
pub fn read_levels(
    coder: &mut Arithmetic,
    block: &mut Block,
    shape: Shape,
) -> Result<(usize, usize)> {
    let Shape {
        logs: (log_width, log_height),
        is_chroma,
        has_start,
    } = shape;
    let (width, height) = (1 << log_width, 1 << log_height);
    let scan = shape.scan();
    let x = read_end(coder, models::END_COLUMN, log_width, is_chroma, has_start);
    let y = read_end(coder, models::END_ROW, log_height, is_chroma, has_start);
    let [x, y] = [x, y].map(|number| finish_end(coder, number));
    if x >= width || y >= height {
        return Err(Error::Invalid("the last coefficient"));
    }
    let end = usize::from(scan.numbers[y * width + x]);
    let chroma = usize::from(is_chroma);
    let used_models = models::USED
        + match (has_start, is_chroma) {
            (true, true) => 39,
            (true, false) => 13 * (log_width.min(log_height).clamp(2, 4) as usize - 2),
            (false, _) => chroma,
        };
    let larger_models = models::LARGER + if has_start { 13 * chroma } else { chroma };
    // The sizes of the coefficients that come later in the order and are near.
    let near = |block: &Block, (x, y): (usize, usize)| {
        let get = |x: usize, y: usize| match x < width && y < height {
            true => i32::from(block[y * width + x]).abs(),
            false => 0,
        };
        [
            get(x + 1, y),
            get(x + 2, y),
            get(x + 1, y + 1),
            get(x, y + 1),
            get(x, y + 2),
        ]
    };
    let count = |near: [i32; 5], least: i32| near.iter().filter(|size| **size > least).count();
    let larger_model = |block: &Block, place: (usize, usize), least: i32, is_end: bool| {
        if !has_start || is_end {
            return larger_models;
        }
        let base = match place.0 + place.1 {
            _ if is_chroma => 0,
            ..3 => 0,
            3..10 => 4,
            _ => 8,
        };
        larger_models + base + 1 + count(near(block, place), least).min(3)
    };
    let mut used = (0, 0);
    for group in (0..=end / GROUP).rev() {
        let mut found = [(0, 0); GROUP];
        let mut amount = 0;
        let numbers = group * GROUP..((group + 1) * GROUP).min(end + 1);
        for number in numbers.rev() {
            let (x, y) = scan.places[number];
            let (x, y) = (usize::from(x), usize::from(y));
            let is_used = number == end || {
                let more = match x + y {
                    _ if !has_start => 0,
                    diagonal => {
                        let count = 1 + count(near(block, (x, y)), 0).min(4);
                        match diagonal {
                            ..2 => count.min(2),
                            2..5 => 2 + count,
                            _ if is_chroma => 2 + count,
                            _ => 7 + count,
                        }
                    }
                };
                coder.bit(used_models + more)
            };
            if is_used {
                block[y * width + x] = 1;
                found[amount] = (x, y);
                amount += 1;
                used = (used.0.max(x + 1), used.1.max(y + 1));
            }
        }
        let found = &found[..amount];
        let is_end = |number: usize| number == 0 && group == end / GROUP;
        let mut sizes = [1; GROUP];
        let mut first_larger = None;
        let mut is_escaped = amount > MODELED;
        for (number, &(x, y)) in found.iter().enumerate().take(MODELED) {
            if coder.bit(larger_model(block, (x, y), 1, is_end(number))) {
                sizes[number] = 2;
                block[y * width + x] = 2;
                is_escaped |= first_larger.is_some();
                first_larger = first_larger.or(Some(number));
            }
        }
        if let Some(number) = first_larger {
            let (x, y) = found[number];
            if coder.bit(larger_model(block, (x, y), 2, is_end(number))) {
                sizes[number] = 3;
                block[y * width + x] = 3;
                is_escaped = true;
            }
        }
        if is_escaped {
            let mut has_larger = false;
            for (number, &(x, y)) in found.iter().enumerate() {
                let base = match (number < MODELED, has_larger) {
                    (false, _) => 1,
                    (true, true) => 2,
                    (true, false) => 3,
                };
                if sizes[number] >= base {
                    let sum = near(block, (x, y)).iter().sum::<i32>() - 5 * base;
                    let parameter = match sum {
                        ..7 => 0,
                        7..14 => 1,
                        14..28 => 2,
                        _ => 3,
                    };
                    sizes[number] = base + read_rest(coder, parameter)?;
                    block[y * width + x] = sizes[number] as i16;
                }
                has_larger |= sizes[number] >= 2;
            }
        }
        for (&(x, y), size) in found.iter().zip(sizes) {
            let size = size as i16;
            let is_negative = coder.even_bit();
            block[y * width + x] = if is_negative {
                size.wrapping_neg()
            } else {
                size
            };
        }
    }
    Ok(used)
}

/// Reads the first part of the column or the row of the last coefficient.
fn read_end(
    coder: &mut Arithmetic,
    model: usize,
    log: u32,
    is_chroma: bool,
    has_start: bool,
) -> usize {
    // By the size, where the models start and how many numbers share each one.
    let (start, shift) = match (has_start, is_chroma) {
        (false, true) => (11, 0),
        (false, false) => (0, 0),
        (true, true) => (18, [0, 0, 1, 2, 2, 2][log as usize - 1]),
        (true, false) => [(0, 0), (0, 0), (3, 1), (6, 1), (10, 1), (15, 2)][log as usize - 1],
    };
    let most = 2 * log as usize - 1;
    let mut number = 0;
    while number < most && coder.bit(model + start + (number >> shift)) {
        number += 1;
    }
    number
}

/// Reads the rest of a large one.
fn finish_end(coder: &mut Arithmetic, number: usize) -> usize {
    if number < 4 {
        return number;
    }
    let count = number as u32 / 2 - 1;
    (2 + number % 2) << count | coder.even_bits(count) as usize
}

/// Reads a large part of a coefficient.
fn read_rest(coder: &mut Arithmetic, parameter: u32) -> Result<i32> {
    /// How many units are counted before the numbers get more bits.
    const COUNTED: [u32; 4] = [6, 5, 6, 3];
    let counted = COUNTED[parameter as usize];
    let mut count = 0;
    while coder.even_bit() {
        count += 1;
        if count > counted + 16 {
            return Err(Error::Invalid("a coefficient"));
        }
    }
    let more = count.saturating_sub(counted);
    let start = match count < counted {
        true => count,
        false => (1 << more) + counted - 1,
    };
    Ok((start << parameter) as i32 + coder.even_bits(more + parameter) as i32)
}
