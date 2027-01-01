//! Reads single bits that were packed by how likely each of them is. The logarithms of how much
//! room is left are whole numbers, so nothing has to be multiplied.

use super::*;

/// The state of a bit: how much room the more and the less likely value need, and the next state
/// after each of them. The more likely value is 1 in the odd ones.
#[rustfmt::skip]
pub(super) const STATES: [(i8, i8, u8, u8); 171] = [
    (6, 5, 2, 1), (2, 12, 3, 6), (2, 12, 4, 6), (1, 16, 7, 5), (1, 16, 8, 10), (5, 6, 11, 9),
    (6, 5, 10, 5), (1, 18, 13, 11), (1, 18, 12, 14), (6, 5, 15, 18), (5, 6, 14, 9),
    (3, 8, 17, 15), (1, 20, 20, 16), (1, 20, 23, 17), (3, 8, 16, 18), (5, 6, 19, 26),
    (3, 9, 22, 24), (3, 9, 21, 19), (5, 6, 24, 26), (4, 7, 27, 25), (1, 22, 34, 28),
    (2, 11, 29, 27), (2, 11, 28, 30), (1, 22, 39, 29), (4, 7, 30, 32), (6, 5, 33, 31),
    (6, 5, 32, 25), (3, 8, 35, 33), (2, 12, 36, 38), (2, 12, 37, 35), (3, 8, 38, 40),
    (6, 5, 41, 48), (6, 5, 40, 31), (5, 6, 43, 41), (1, 24, 94, 42), (3, 8, 45, 43),
    (2, 12, 42, 44), (2, 12, 47, 45), (3, 8, 44, 46), (1, 24, 125, 47), (5, 6, 46, 48),
    (6, 5, 49, 49), (2, 13, 152, 164), (4, 7, 51, 49), (3, 9, 164, 168), (3, 9, 55, 51),
    (4, 7, 168, 170), (2, 13, 67, 55), (6, 5, 170, 49), (6, 5, 51, 170), (1, 72, 50, 74),
    (4, 7, 53, 49), (1, 61, 50, 74), (3, 8, 55, 49), (1, 51, 52, 76), (3, 9, 57, 51),
    (1, 46, 54, 76), (2, 10, 59, 53), (1, 43, 56, 78), (2, 11, 61, 53), (1, 41, 58, 80),
    (2, 12, 63, 55), (1, 39, 60, 82), (2, 12, 65, 55), (1, 37, 62, 84), (2, 13, 67, 57),
    (1, 36, 64, 86), (1, 14, 69, 59), (1, 35, 66, 88), (1, 14, 71, 59), (1, 34, 68, 90),
    (1, 15, 73, 61), (1, 33, 70, 92), (1, 15, 75, 61), (1, 32, 72, 94), (1, 15, 77, 63),
    (1, 31, 74, 96), (1, 16, 79, 65), (1, 31, 76, 98), (1, 16, 81, 67), (1, 30, 78, 100),
    (1, 17, 83, 67), (1, 29, 80, 102), (1, 17, 85, 69), (1, 29, 82, 104), (1, 18, 87, 71),
    (1, 28, 84, 104), (1, 18, 89, 73), (1, 28, 86, 108), (1, 18, 91, 73), (1, 27, 88, 108),
    (1, 19, 93, 75), (1, 27, 90, 112), (1, 19, 95, 77), (1, 26, 92, 112), (1, 20, 97, 79),
    (1, 26, 94, 114), (1, 20, 99, 81), (1, 25, 96, 116), (1, 20, 101, 83), (1, 25, 98, 118),
    (1, 21, 103, 83), (1, 24, 100, 120), (1, 21, 105, 85), (1, 24, 102, 122), (1, 22, 107, 87),
    (1, 23, 104, 124), (1, 22, 109, 89), (1, 23, 106, 126), (1, 22, 111, 91), (1, 22, 108, 128),
    (1, 23, 113, 93), (1, 22, 110, 130), (1, 23, 115, 95), (1, 22, 112, 132), (1, 24, 117, 97),
    (1, 21, 114, 134), (1, 24, 119, 99), (1, 21, 116, 136), (1, 25, 121, 101), (1, 20, 118, 136),
    (1, 25, 123, 103), (1, 20, 120, 138), (1, 26, 125, 105), (1, 20, 122, 140), (1, 26, 127, 107),
    (1, 19, 124, 142), (1, 27, 129, 107), (1, 19, 126, 144), (1, 27, 131, 111), (1, 18, 128, 146),
    (1, 28, 133, 111), (1, 18, 130, 146), (1, 28, 135, 115), (1, 18, 132, 148), (1, 29, 137, 115),
    (1, 17, 134, 150), (1, 29, 139, 117), (1, 17, 136, 152), (1, 30, 141, 119), (1, 16, 138, 152),
    (1, 31, 143, 121), (1, 16, 140, 154), (1, 31, 145, 123), (1, 15, 142, 156), (1, 32, 147, 125),
    (1, 15, 144, 158), (1, 33, 149, 127), (1, 15, 146, 158), (1, 34, 151, 129), (1, 14, 148, 160),
    (1, 35, 153, 131), (1, 14, 150, 160), (1, 36, 155, 133), (2, 13, 152, 162), (1, 37, 157, 135),
    (2, 12, 154, 164), (1, 39, 159, 137), (2, 12, 156, 164), (1, 41, 161, 139), (2, 11, 158, 166),
    (1, 43, 163, 141), (2, 10, 160, 166), (1, 46, 165, 143), (3, 9, 162, 168), (1, 51, 167, 143),
    (3, 8, 164, 170), (1, 61, 169, 145), (4, 7, 166, 170), (1, 72, 169, 145), (6, 5, 168, 49),
];

/// The logarithm of 256.
const BYTE: i32 = 36;

/// `2.pow(8 * i / 36 + 8)`, rounded down.
#[rustfmt::skip]
const POWERS: [u32; 36] = [
    256, 298, 348, 406, 474, 552, 645, 752, 877, 1024, 1194, 1393,
    1625, 1896, 2211, 2580, 3010, 3511, 4096, 4778, 5573, 6501, 7584, 8847,
    10321, 12040, 14045, 16384, 19112, 22295, 26007, 30339, 35391, 41285, 48160, 56180,
];

/// How much room there is for a logarithm, from -108 on.
const ROOM: [u32; 145] = {
    let mut room = [0; 145];
    let mut at = 0;
    while at < 145 {
        let power = POWERS[at % 36];
        room[at] = match at / 36 {
            0 => 0,
            1 => power >> 8,
            part => power << (8 * (part - 2)),
        };
        at += 1;
    }
    room
};

pub(super) fn room(logarithm: i32) -> i32 {
    ROOM[(logarithm + 3 * BYTE).clamp(0, 144) as usize] as i32
}

/// Where bits come from. Tests have another source, which makes them up.
pub(super) trait Source {
    fn bit(&mut self, state: &mut u8) -> bool;

    /// Whether the data ended too early. All bits are 0 then.
    fn has_failed(&self) -> bool;

    fn fail(&mut self);

    /// Reads a number whose size comes first.
    fn number(&mut self, states: &mut Number) -> u32 {
        let size = (0..MOST_BITS).find(|&size| self.bit(&mut states.size[size]));
        let Some(size) = size.filter(|_| !self.has_failed()) else {
            self.fail();
            return 0;
        };
        // The bits before decide which state the next one has.
        let node = (0..size).fold(1, |node, _| {
            node << 1 | usize::from(self.bit(&mut states.rest[size][node]))
        });
        node as u32 - 1
    }
}

pub(super) struct Bits<'a> {
    data: Bytes<'a>,
    /// What is in the data, and what this is compared to.
    value: i32,
    limit: i32,
    /// The logarithm of the limit.
    left: i32,
    /// How much the limit can shrink before anything else has to change.
    spare: i32,
    has_failed: bool,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        let (first, rest) = data.split_at(data.len().min(3));
        let value = first
            .iter()
            .fold(0, |value, &byte| value << 8 | i32::from(byte));
        let limit = 1 << 24;
        Bits {
            data: Bytes(rest),
            value,
            limit,
            left: BYTE,
            spare: (limit - value).min(limit - room(BYTE - 1)),
            has_failed: false,
        }
    }

    fn fill(&mut self) {
        match self.data.byte() {
            Ok(byte) => {
                self.value = self.value << 8 | i32::from(byte);
                self.limit <<= 8;
                self.left += BYTE;
            }
            Err(_) => self.has_failed = true,
        }
    }
}

impl Source for Bits<'_> {
    fn has_failed(&self) -> bool {
        self.has_failed
    }

    fn fail(&mut self) {
        self.has_failed = true;
    }

    fn bit(&mut self, state: &mut u8) -> bool {
        if self.has_failed {
            return false;
        }
        let (more, less, after_more, after_less) = STATES[usize::from(*state)];
        let likely = *state & 1 == 1;
        let less = i32::from(less);
        let size = room(self.left - less);
        self.limit -= size;
        self.spare -= size;
        if self.spare > 0 {
            return likely;
        }
        let bit = if self.limit > self.value {
            self.left -= i32::from(more);
            while self.left < BYTE && self.limit > room(self.left) {
                self.left += 1;
            }
            if self.left <= 0 {
                self.fill();
            }
            *state = after_more;
            likely
        } else {
            self.value -= self.limit;
            self.limit = size;
            self.left -= less;
            if self.left <= 0 {
                self.fill();
            }
            if self.left <= 0 && !self.has_failed {
                self.fill();
                while room(self.left - 1) >= self.limit {
                    self.left -= 1;
                }
            }
            *state = after_less;
            !likely
        };
        self.spare = self.limit - self.value.max(room(self.left - 1));
        bit && !self.has_failed
    }
}

const MOST_BITS: usize = 10;

/// The states of the bits of a number.
#[derive(Clone)]
pub(super) struct Number {
    size: [u8; MOST_BITS],
    rest: [[u8; 1 << MOST_BITS]; MOST_BITS],
}

impl Default for Number {
    fn default() -> Number {
        Number {
            size: [0; MOST_BITS],
            rest: [[0; 1 << MOST_BITS]; MOST_BITS],
        }
    }
}
