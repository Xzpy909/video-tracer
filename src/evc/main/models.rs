//! The models for the bits of the Main profile, and how they start.

pub use crate::evc::arithmetic::*;

/// Where the models are that the Baseline profile does not have. The others are shared.
pub const SKIPS: usize = BASELINE_COUNT;
/// Whether a block is not predicted from other pictures.
pub const KIND: usize = SKIPS + 2;
/// Whether it is copied from the same picture.
pub const COPY: usize = KIND + 3;
pub const MERGE: usize = COPY + 2;
pub const MERGE_NUMBER: usize = MERGE + 1;
/// What is missing if both lists are used.
pub const BOTH: usize = MERGE_NUMBER + 5;
pub const PRECISION: usize = BOTH + 2;
/// Whether a candidate is changed by a step, and how.
pub const STEP: usize = PRECISION + 4;
pub const STEP_GROUP: usize = STEP + 1;
pub const STEP_NUMBER: usize = STEP_GROUP + 2;
pub const STEP_LENGTH: usize = STEP_NUMBER + 3;
pub const STEP_SIDE: usize = STEP_LENGTH + 7;
/// Whether a block turns, and how.
pub const TURN: usize = STEP_SIDE + 2;
pub const TURN_THIRD: usize = TURN + 2;
pub const TURN_NUMBER: usize = TURN_THIRD + 1;
pub const TURN_START: usize = TURN_NUMBER + 5;
pub const TURN_ZERO: usize = TURN_START + 1;
/// Whether the direction is one of the two most likely ones.
pub const LIKELY: usize = TURN_ZERO + 2;
pub const LIKELY_NUMBER: usize = LIKELY + 1;
pub const CHROMA_MODE: usize = LIKELY_NUMBER + 1;
/// Whether a block is split in one direction, and how.
pub const HALVE: usize = CHROMA_MODE + 1;
pub const HALVE_ACROSS: usize = HALVE + 15;
pub const HALVE_TWICE: usize = HALVE_ACROSS + 5;
/// Whether the parts come from right to left.
pub const REVERSE: usize = HALVE_TWICE + 1;
pub const ONLY_INTRA: usize = REVERSE + 14;
/// Whether the adaptive filter is used.
pub const ADAPTIVE: usize = ONLY_INTRA + 3;
/// The transforms of intra blocks.
pub const SIDES: usize = ADAPTIVE + 1;
/// Whether only a part of a block has coefficients, and which.
pub const PARTIAL: usize = SIDES + 1;
pub const PARTIAL_QUARTER: usize = PARTIAL + 2;
pub const PARTIAL_ROWS: usize = PARTIAL_QUARTER + 1;
pub const PARTIAL_END: usize = PARTIAL_ROWS + 3;
/// The last coefficient, and how large they are.
pub const END_COLUMN: usize = PARTIAL_END + 1;
pub const END_ROW: usize = END_COLUMN + 21;
pub const USED: usize = END_ROW + 21;
pub const LARGER: usize = USED + 47;
pub const RUNS: usize = LARGER + 18;
pub const LEVELS: usize = RUNS + 24;
const _: () = assert!(LEVELS + 24 == COUNT);

/// The start of each group of models, for B pictures in the second list. Four bits are for how
/// much the quantizer changes it, and the others for where it starts.
#[rustfmt::skip]
const STARTS: &[(usize, &[u16], &[u16])] = &[
    (DIRECTION, &[0, 0], &[242, 80]),
    (REFERENCE, &[0, 0], &[288, 0]),
    (ANY, &[0], &[794]),
    (CODED, &[664], &[368]),
    (CODED + 1, &[384], &[416]),
    (CODED + 2, &[320], &[288]),
    (LAST, &[421, 337], &[33, 790]),
    (DIFFERENCE, &[0], &[18]),
    (QUANTIZER, &[4], &[4]),
    (SKIPS, &[0, 0], &[711, 233]),
    (KIND, &[64, 0, 0], &[481, 16, 368]),
    (COPY, &[0, 0], &[711, 233]),
    (MERGE, &[0], &[464]),
    (MERGE_NUMBER, &[0, 0, 0, 496, 496], &[18, 128, 146, 37, 69]),
    (BOTH, &[0, 0], &[49, 17]),
    (PRECISION, &[0, 0, 0, 496], &[773, 101, 421, 199]),
    (STEP, &[0], &[194]),
    (STEP_GROUP, &[0, 0], &[453, 48]),
    (STEP_NUMBER, &[0, 0, 0], &[49, 129, 82]),
    (STEP_LENGTH, &[0, 0, 0, 0, 0, 0, 0], &[179, 5, 133, 131, 227, 64, 128]),
    (STEP_SIDE, &[0, 0], &[161, 33]),
    (TURN, &[0, 0], &[320, 210]),
    (TURN_THIRD, &[0], &[225]),
    (TURN_NUMBER, &[0, 0, 0, 0, 0], &[193, 129, 32, 323, 0]),
    (TURN_START, &[0], &[161]),
    (TURN_ZERO, &[0, 0], &[547, 645]),
    (LIKELY, &[263], &[225]),
    (LIKELY_NUMBER, &[436], &[724]),
    (CHROMA_MODE, &[465], &[560]),
    (
        HALVE,
        &[145, 560, 528, 308, 594, 560, 180, 500, 626, 84, 406, 662, 320, 36, 340],
        &[536, 726, 594, 66, 338, 528, 258, 404, 464, 98, 342, 370, 384, 256, 65],
    ),
    (HALVE_ACROSS, &[0, 417, 389, 99, 0], &[0, 128, 81, 49, 0]),
    (HALVE_TWICE, &[257], &[225]),
    (
        REVERSE,
        &[0, 0, 0, 0, 0, 0, 545, 0, 481, 515, 0, 32, 0, 0],
        &[0, 0, 0, 0, 0, 0, 577, 0, 481, 2, 0, 97, 0, 0],
    ),
    (ONLY_INTRA, &[64, 0, 0], &[481, 16, 368]),
    (SIDES, &[512], &[673]),
    (
        END_COLUMN,
        &[762, 310, 288, 828, 342, 451, 502, 51, 97, 416, 662, 890, 340, 146, 20, 337, 468, 975,
          216, 66, 54],
        &[892, 84, 581, 600, 278, 419, 372, 568, 408, 485, 338, 632, 666, 732, 17, 178, 180,
          585, 581, 34, 257],
    ),
    (
        END_ROW,
        &[81, 440, 4, 534, 406, 226, 370, 370, 259, 38, 598, 792, 860, 312, 88, 662, 924, 161,
          248, 20, 54],
        &[470, 376, 323, 276, 602, 52, 340, 600, 376, 378, 598, 502, 730, 538, 17, 195, 504,
          378, 320, 160, 572],
    ),
    (
        USED,
        &[387, 98, 233, 346, 717, 306, 233, 37, 321, 293, 244, 37, 329, 645, 408, 493, 164, 781,
          101, 179, 369, 871, 585, 244, 361, 147, 416, 408, 628, 352, 406, 502, 566, 466, 54,
          97, 521, 113, 147, 519, 36, 297, 132, 457, 308, 231, 534],
        &[66, 34, 241, 321, 293, 113, 35, 83, 226, 519, 553, 229, 751, 224, 129, 133, 162, 227,
          178, 165, 532, 417, 357, 33, 489, 199, 387, 939, 133, 515, 32, 131, 3, 305, 579, 323,
          65, 99, 425, 453, 291, 329, 679, 683, 391, 751, 51],
    ),
    (
        LARGER,
        &[40, 225, 306, 272, 85, 120, 389, 664, 209, 322, 291, 536, 338, 709, 54, 244, 19, 566],
        &[38, 352, 340, 19, 305, 258, 18, 33, 209, 773, 517, 406, 719, 741, 613, 295, 37, 498],
    ),
    (
        RUNS,
        &[48, 112, 128, 0, 321, 82, 419, 160, 385, 323, 353, 129, 225, 193, 387, 389, 453, 227,
          453, 161, 421, 161, 481, 225],
        &[129, 178, 453, 97, 583, 259, 517, 259, 453, 227, 871, 355, 291, 227, 195, 97, 161, 65,
          97, 33, 65, 1, 1003, 227],
    ),
    (
        LEVELS,
        &[416, 98, 128, 66, 32, 82, 17, 48, 272, 112, 52, 50, 448, 419, 385, 355, 161, 225, 82,
          97, 210, 0, 416, 224],
        &[805, 775, 775, 581, 355, 389, 65, 195, 48, 33, 224, 225, 775, 227, 355, 161, 129, 97,
          33, 65, 16, 1, 841, 355],
    ),
];

/// The models at the start of a tile. Streams can leave out the better start.
pub fn start(has_start: bool, has_both: bool, quantizer: i32) -> [u16; COUNT] {
    if !has_start {
        return [256 << 1; COUNT];
    }
    let begin = |value: u16| {
        let size = |bits: u16| match bits & 1 {
            0 => i32::from(bits >> 1),
            _ => -i32::from(bits >> 1),
        };
        let (slope, offset) = (size(value & 15) << 5, size(value >> 4) << 8);
        let state = (slope * quantizer + offset + 4096) >> 4;
        match state.clamp(1, 511) as u16 {
            state @ 257.. => (512 - state) << 1,
            state => state << 1 | 1,
        }
    };
    let mut models = [begin(0); COUNT];
    for (at, others, both) in STARTS {
        let values = if has_both { both } else { others };
        for (model, value) in models[*at..].iter_mut().zip(*values) {
            *model = begin(*value);
        }
    }
    models
}
