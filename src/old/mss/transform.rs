//! What MSA1 and MTS2 share: blocks of 8x8 samples with a transform.

use crate::picture::Plane;

/// For the quality 50. These are the matrices of the JPEG standard.
#[rustfmt::skip]
const MATRICES: [[i32; 64]; 2] = [
    [
        16, 11, 10, 16, 24, 40, 51, 61,
        12, 12, 14, 19, 26, 58, 60, 55,
        14, 13, 16, 24, 40, 57, 69, 56,
        14, 17, 22, 29, 51, 87, 80, 62,
        18, 22, 37, 56, 68, 109, 103, 77,
        24, 35, 55, 64, 81, 104, 113, 92,
        49, 64, 78, 87, 103, 121, 120, 101,
        72, 92, 95, 98, 112, 100, 103, 99,
    ],
    [
        17, 18, 24, 47, 99, 99, 99, 99,
        18, 21, 26, 66, 99, 99, 99, 99,
        24, 26, 56, 99, 99, 99, 99, 99,
        47, 66, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

/// The quantizers for a quality from 1 to 100.
pub(super) fn matrix(quality: u8, is_chroma: bool) -> [i32; 64] {
    let quality = i32::from(quality);
    MATRICES[usize::from(is_chroma)].map(|value| match quality {
        50.. => (value * (200 - 2 * quality) + 50) / 100,
        _ => (5000 * value / quality + 50) / 100,
    })
}

/// Predicts the first coefficient of a block. `near` has those of the block before, of the one
/// above that and of the one above.
pub(super) fn predict((x, y): (usize, usize), near: [i32; 3]) -> i32 {
    let [before, corner, above] = near;
    match (x, y) {
        (0, 0) => 0,
        (_, 0) => before,
        (0, _) => above,
        _ if above.abs_diff(corner) <= before.abs_diff(corner) => before,
        _ => above,
    }
}

/// The transform in one direction. All numbers can wrap around.
fn transform(values: [i32; 8], scale: impl Fn(i32) -> i32, shift: u32) -> [i32; 8] {
    let [v0, v1, v2, v3, v4, v5, v6, v7] = values;
    let sum = |pairs: [(i32, i32); 2]| {
        let [first, second] = pairs.map(|(factor, value)| value.wrapping_mul(factor));
        first.wrapping_add(second)
    };
    let (a, b) = (v3.wrapping_add(v7), v1.wrapping_add(v5));
    let c = sum([(77062, a), (51491, b)]);
    let d = sum([(77062, b), (-51491, a)]);
    let odd = [
        sum([(39410, v1), (-58980, v7)]).wrapping_add(c),
        sum([(33410, v3), (-167963, v5)]).wrapping_add(d),
        sum([(-33410, v5), (-167963, v3)]).wrapping_add(c),
        sum([(-39409, v7), (-58980, v1)]).wrapping_add(d),
    ];
    let (e, f) = (
        sum([(35470, v6), (85623, v2)]),
        sum([(35470, v2), (-85623, v6)]),
    );
    let (g, h) = (scale(v0.wrapping_add(v4)), scale(v0.wrapping_sub(v4)));
    let even = [
        g.wrapping_add(e),
        h.wrapping_add(f),
        h.wrapping_sub(f),
        g.wrapping_sub(e),
    ];
    std::array::from_fn(|at| match at {
        0..4 => even[at].wrapping_add(odd[at]) >> shift,
        _ => even[7 - at].wrapping_sub(odd[7 - at]) >> shift,
    })
}

/// Transforms a block and puts it at this place.
pub(super) fn draw(block: &mut [i32; 64], plane: &mut Plane<u8>, at: usize) {
    for row in block.as_chunks_mut::<8>().0 {
        *row = transform(*row, |value| (value << 16).wrapping_add(0x2000), 13);
    }
    for x in 0..8 {
        let column = std::array::from_fn(|y| block[8 * y + x]);
        let column = transform(column, |value| value.wrapping_add(32) << 16, 22);
        for (y, value) in column.into_iter().enumerate() {
            plane.samples[at + y * plane.width + x] = (value + 128).clamp(0, 255) as u8;
        }
    }
}
