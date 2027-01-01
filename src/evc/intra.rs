//! Prediction of EVC blocks from the samples around them.

/// The symbol for each way to predict, by the ways of the blocks to the left and above, plus
/// one. The first ones stand for blocks that have none.
pub const SYMBOLS: [[[u8; 5]; 6]; 6] = [
    [
        [0, 2, 3, 1, 4],
        [0, 2, 1, 3, 4],
        [0, 2, 1, 3, 4],
        [1, 2, 0, 3, 4],
        [0, 2, 1, 3, 4],
        [0, 1, 2, 3, 4],
    ],
    [
        [1, 0, 2, 3, 4],
        [0, 1, 2, 3, 4],
        [0, 1, 2, 3, 4],
        [1, 2, 0, 3, 4],
        [0, 1, 3, 2, 4],
        [0, 2, 1, 4, 3],
    ],
    [
        [1, 0, 2, 3, 4],
        [1, 0, 2, 3, 4],
        [1, 0, 2, 3, 4],
        [2, 0, 1, 3, 4],
        [1, 0, 3, 2, 4],
        [0, 1, 2, 4, 3],
    ],
    [
        [1, 0, 2, 3, 4],
        [0, 2, 1, 3, 4],
        [1, 0, 2, 3, 4],
        [1, 2, 0, 3, 4],
        [0, 1, 2, 3, 4],
        [0, 2, 1, 4, 3],
    ],
    [
        [0, 1, 2, 3, 4],
        [0, 3, 2, 1, 4],
        [1, 0, 2, 3, 4],
        [1, 2, 0, 3, 4],
        [1, 2, 3, 0, 4],
        [0, 2, 1, 4, 3],
    ],
    [
        [0, 1, 2, 3, 4],
        [0, 1, 2, 4, 3],
        [0, 1, 2, 4, 3],
        [0, 2, 1, 4, 3],
        [0, 1, 2, 3, 4],
        [0, 1, 2, 4, 3],
    ],
];

/// The samples around a block. Both start with the one in the corner.
pub struct Edges {
    pub top: [u16; 1 + 128],
    pub left: [u16; 1 + 128],
}

/// Calls `set` for each row with its samples.
pub fn predict(mode: u8, edges: &Edges, size: usize, mut set: impl FnMut(usize, &[u16])) {
    let Edges { top, left } = edges;
    let mut room = [0; 64];
    let row = &mut room[..size];
    match mode {
        0 => {
            let sum =
                |samples: &[u16]| samples.iter().map(|&sample| u32::from(sample)).sum::<u32>();
            let sum = sum(&top[1..][..size]) + sum(&left[1..][..size]) + size as u32;
            row.fill((sum / (2 * size as u32)) as u16);
            (0..size).for_each(|y| set(y, row));
        }
        1 => {
            for y in 0..size {
                row.fill(left[1 + y]);
                set(y, row);
            }
        }
        2 => (0..size).for_each(|y| set(y, &top[1..][..size])),
        3 => {
            // Diagonals that come from the top left.
            let mut line = [0; 128];
            for (target, sample) in line.iter_mut().zip(left[1..size].iter().rev().chain(top)) {
                *target = *sample;
            }
            (0..size).for_each(|y| set(y, &line[size - 1 - y..][..size]));
        }
        _ => {
            // From the top right and the bottom left at the same time.
            let mut line = [0; 128];
            for (i, target) in line[..2 * size - 1].iter_mut().enumerate() {
                *target = (top[2 + i] + left[2 + i]) >> 1;
            }
            (0..size).for_each(|y| set(y, &line[y..][..size]));
        }
    }
}
