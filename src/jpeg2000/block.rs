//! The coefficients of a block, one bit of all of them after the other, from the largest to the
//! smallest. Each bit is guessed from what is known about the neighbors.

/// How likely the less likely bit is, the next states after the likely and the unlikely one, and
/// whether the unlikely one becomes the likely one.
const STATES: [(u16, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0ac1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1c01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1c01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0ac1, 31, 28, false),
    (0x09c1, 32, 29, false),
    (0x08a1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02a1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// The same for a state and its likely bit in one number.
#[derive(Clone, Copy)]
struct State {
    size: u32,
    /// The next number after the likely bit, and after the other.
    next: [u8; 2],
}

const BOTH_STATES: [State; 94] = {
    let mut all = [State {
        size: 0,
        next: [0; 2],
    }; 94];
    let mut at = 0;
    while at < 94 {
        let (size, likely, unlikely, is_turned) = STATES[at / 2];
        let bit = (at % 2) as u8;
        all[at] = State {
            size: size as u32,
            next: [2 * likely + bit, 2 * unlikely + (bit ^ is_turned as u8)],
        };
        at += 1;
    }
    all
};

/// The places of the contexts: 9 for whether a coefficient is there, 5 for signs, 3 for more bits
/// of a coefficient, and the last two for four zeros at once and for bits without a guess.
const SIGNS: usize = 9;
const MORE: usize = 14;
const ZEROS: usize = 17;
const EVEN: usize = 18;

/// Where all contexts start.
const START: [u8; 19] = {
    let mut all = [0; 19];
    all[0] = 2 * 4;
    all[ZEROS] = 2 * 3;
    all[EVEN] = 2 * 46;
    all
};

/// Reads bits that were stored with a guess (the MQ coder), or as they are.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    code: u32,
    range: u32,
    /// How many bits of `code` can be used before the next byte.
    left: u32,
}

impl<'a> Bits<'a> {
    fn byte(&self, at: usize) -> u32 {
        // There is a marker behind the end.
        self.data.get(at).map_or(0xff, |&byte| byte.into())
    }

    fn guessed(data: &'a [u8]) -> Bits<'a> {
        let mut bits = Bits {
            data,
            at: 0,
            code: 0,
            range: 0x8000,
            left: 0,
        };
        bits.code = bits.byte(0) << 16;
        bits.fill();
        bits.code <<= 7;
        bits.left -= 7;
        bits
    }

    fn plain(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            at: 0,
            code: 0,
            range: 0,
            left: 0,
        }
    }

    fn fill(&mut self) {
        let next = self.byte(self.at + 1);
        if self.byte(self.at) != 0xff {
            self.at += 1;
            self.code += next << 8;
            self.left = 8;
        } else if next > 0x8f {
            self.code += 0xff00;
            self.left = 8;
        } else {
            self.at += 1;
            self.code += next << 9;
            self.left = 7;
        }
    }

    #[inline(always)]
    fn read(&mut self, context: &mut u8) -> bool {
        let State { size, next } = BOTH_STATES[usize::from(*context)];
        let likely = *context & 1 != 0;
        self.range -= size;
        let is_upper = self.code >> 16 >= size;
        if is_upper {
            self.code -= size << 16;
            if self.range & 0x8000 != 0 {
                return likely;
            }
        }
        // The likely bit has the larger part, whichever that is.
        let is_likely = is_upper == (self.range >= size);
        if !is_upper {
            self.range = size;
        }
        *context = next[usize::from(!is_likely)];
        loop {
            if self.left == 0 {
                self.fill();
            }
            self.range <<= 1;
            self.code <<= 1;
            self.left -= 1;
            if self.range & 0x8000 != 0 {
                return likely == is_likely;
            }
        }
    }

    /// A bit that was stored as it is.
    fn read_plain(&mut self) -> bool {
        if self.left == 0 {
            // The byte after one with 255 has only 7 bits.
            self.left = if self.code == 0xff { 7 } else { 8 };
            self.code = self.byte(self.at);
            self.at += 1;
        }
        self.left -= 1;
        self.code >> self.left & 1 != 0
    }
}

/// What is known about a coefficient. The first 8 bits tell which neighbors are there, and the next
/// 4 which of the first 4 are negative.
const RIGHT: u16 = 1;
const LEFT: u16 = 1 << 1;
const BELOW: u16 = 1 << 2;
const ABOVE: u16 = 1 << 3;
const BELOW_RIGHT: u16 = 1 << 4;
const BELOW_LEFT: u16 = 1 << 5;
const ABOVE_RIGHT: u16 = 1 << 6;
const ABOVE_LEFT: u16 = 1 << 7;
const NEIGHBORS: u16 = 0xff;
/// How far the sign of a neighbor is from the bit that tells whether it is there.
const NEGATIVE: u32 = 8;
/// It is there itself.
const THERE: u16 = 1 << 12;
/// The first kind of pass did it already.
const DONE: u16 = 1 << 13;
/// It has more than one bit.
const SMALLER: u16 = 1 << 14;

/// What coefficients in the last row of four do not know if the rows below are independent.
const ROW_BELOW: u16 = BELOW | BELOW_LEFT | BELOW_RIGHT | BELOW << NEGATIVE;

/// The context for whether a coefficient is there, by orientation and neighbors.
const THERE_CONTEXTS: [[u8; 256]; 4] = {
    let mut all = [[0; 256]; 4];
    let mut at = 0;
    while at < 4 * 256 {
        let (orientation, flags) = (at / 256, (at % 256) as u16);
        let beside = (flags & (LEFT | RIGHT)).count_ones();
        let over = (flags & (ABOVE | BELOW)).count_ones();
        let corners = (flags >> 4).count_ones();
        let (beside, over) = if orientation == 1 {
            (over, beside)
        } else {
            (beside, over)
        };
        all[orientation][at % 256] = if orientation == 3 {
            match (corners, beside + over) {
                (3.., _) => 8,
                (2, 1..) => 7,
                (2, 0) => 6,
                (1, 2..) => 5,
                (1, 1) => 4,
                (1, 0) => 3,
                (_, 2..) => 2,
                (_, count) => count as u8,
            }
        } else {
            match (beside, over, corners) {
                (2, _, _) => 8,
                (1, 1.., _) => 7,
                (1, _, 1..) => 6,
                (1, _, _) => 5,
                (_, 2, _) => 4,
                (_, 1, _) => 3,
                (_, _, 2..) => 2,
                (_, _, count) => count as u8,
            }
        };
        at += 1;
    }
    all
};

/// The context for a sign, and whether the bit is turned around. By the 4 neighbors and their signs.
const SIGN_CONTEXTS: [(u8, bool); 256] = {
    /// -1, 0 or 1 for two neighbors.
    const fn sum(flags: u16, first: u16, second: u16) -> i32 {
        const fn one(flags: u16, neighbor: u16) -> i32 {
            if flags & neighbor == 0 {
                0
            } else if flags & neighbor << 4 == 0 {
                1
            } else {
                -1
            }
        }
        let sum = one(flags, first) + one(flags, second);
        sum.signum()
    }
    let mut all = [(0, false); 256];
    let mut at = 0;
    while at < 256 {
        let beside = sum(at as u16, LEFT, RIGHT);
        let over = sum(at as u16, ABOVE, BELOW);
        let is_turned = beside < 0 || beside == 0 && over < 0;
        let number = match (beside.abs(), beside * over) {
            (0, _) => over.abs(),
            (_, product) => 3 + product,
        };
        all[at] = (SIGNS as u8 + number as u8, is_turned);
        at += 1;
    }
    all
};

/// Data of some passes that does not depend on the data before it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Segment {
    pub passes: u32,
    pub size: usize,
}

/// How the passes are stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Style(pub u8);

impl Style {
    /// Small bits are stored without a guess.
    pub fn is_plain(self) -> bool {
        self.0 & 1 != 0
    }

    /// The contexts start anew with each pass.
    fn forgets(self) -> bool {
        self.0 & 2 != 0
    }

    /// Each pass is a segment.
    pub fn has_single_passes(self) -> bool {
        self.0 & 4 != 0
    }

    /// Groups of four rows do not depend on those below.
    pub fn is_causal(self) -> bool {
        self.0 & 8 != 0
    }

    /// There is a mark after each third pass.
    fn has_marks(self) -> bool {
        self.0 & 0x20 != 0
    }

    /// Blocks can be in the faster way of HTJ2K.
    pub fn is_fast(self) -> bool {
        self.0 & 0x40 != 0
    }

    /// Blocks can also be in the older way then.
    pub fn is_mixed(self) -> bool {
        self.0 & 0x80 != 0
    }
}

/// The coefficients of a block while they are read.
struct Passes {
    /// The sign is the highest bit, and the rest is the size.
    samples: Vec<u32>,
    /// The same size with one more row and column on each side.
    flags: Vec<u16>,
    width: usize,
    height: usize,
    contexts: [u8; 19],
    orientation: usize,
    is_causal: bool,
}

impl Passes {
    fn mark(&mut self, place: usize, sign: u32) {
        let stride = self.width + 2;
        let sign = (sign >> 31) as u16;
        self.flags[place] |= THERE;
        for (place, flag) in [
            (place - 1, RIGHT),
            (place + 1, LEFT),
            (place - stride, BELOW),
            (place + stride, ABOVE),
        ] {
            self.flags[place] |= flag | (flag * sign) << NEGATIVE;
        }
        self.flags[place - stride - 1] |= BELOW_RIGHT;
        self.flags[place - stride + 1] |= BELOW_LEFT;
        self.flags[place + stride - 1] |= ABOVE_RIGHT;
        self.flags[place + stride + 1] |= ABOVE_LEFT;
    }

    /// The flags of a coefficient as they count for its neighbors.
    #[inline(always)]
    fn known(&self, place: usize, y: usize) -> u16 {
        let flags = self.flags[place];
        if self.is_causal && y % 4 == 3 {
            flags & !ROW_BELOW
        } else {
            flags
        }
    }

    /// Reads the sign of a coefficient that turns out to be there.
    #[inline]
    fn start(&mut self, bits: &mut Bits, at: usize, place: usize, known: u16, value: u32) {
        let (context, is_turned) = SIGN_CONTEXTS[usize::from(known & 15 | known >> 4 & 0xf0)];
        let sign = bits.read(&mut self.contexts[usize::from(context)]) != is_turned;
        let sign = u32::from(sign) << 31;
        self.samples[at] = sign | value;
        self.mark(place, sign);
    }

    /// Coefficients that are not there yet, but have neighbors that are.
    fn spread(&mut self, bits: &mut Bits, value: u32, is_plain: bool) {
        for top in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in top..self.height.min(top + 4) {
                    let place = (y + 1) * (self.width + 2) + x + 1;
                    let known = self.known(place, y);
                    if known & NEIGHBORS == 0 || known & THERE != 0 {
                        continue;
                    }
                    let at = y * self.width + x;
                    if is_plain {
                        if bits.read_plain() {
                            let sign = u32::from(bits.read_plain()) << 31;
                            self.samples[at] = sign | value;
                            self.mark(place, sign);
                        }
                    } else {
                        let context =
                            THERE_CONTEXTS[self.orientation][usize::from(known & NEIGHBORS)];
                        if bits.read(&mut self.contexts[usize::from(context)]) {
                            self.start(bits, at, place, known, value);
                        }
                    }
                    self.flags[place] |= DONE;
                }
            }
        }
    }

    /// Another bit for those that were there before this bit.
    fn refine(&mut self, bits: &mut Bits, bit: u32, is_plain: bool) {
        for top in (0..self.height).step_by(4) {
            for x in 0..self.width {
                for y in top..self.height.min(top + 4) {
                    let place = (y + 1) * (self.width + 2) + x + 1;
                    let known = self.known(place, y);
                    if known & (THERE | DONE) != THERE {
                        continue;
                    }
                    let is_set = if is_plain {
                        bits.read_plain()
                    } else {
                        let context = if known & SMALLER != 0 {
                            MORE + 2
                        } else {
                            MORE + usize::from(known & NEIGHBORS != 0)
                        };
                        bits.read(&mut self.contexts[context])
                    };
                    let sample = &mut self.samples[y * self.width + x];
                    *sample = *sample & !bit | if is_set { bit } else { 0 } | bit >> 1;
                    self.flags[place] |= SMALLER;
                }
            }
        }
    }

    /// All the others.
    fn clean(&mut self, bits: &mut Bits, value: u32) {
        let stride = self.width + 2;
        for top in (0..self.height).step_by(4) {
            for x in 0..self.width {
                let mut first = top;
                let mut is_there = false;
                let has_four = top + 4 <= self.height;
                let all = NEIGHBORS | THERE | DONE;
                if has_four
                    && (top..top + 4).all(|y| self.known((y + 1) * stride + x + 1, y) & all == 0)
                {
                    if !bits.read(&mut self.contexts[ZEROS]) {
                        continue;
                    }
                    first += 2 * usize::from(bits.read(&mut self.contexts[EVEN]));
                    first += usize::from(bits.read(&mut self.contexts[EVEN]));
                    is_there = true;
                }
                for y in first..self.height.min(top + 4) {
                    let place = (y + 1) * stride + x + 1;
                    let known = self.known(place, y);
                    if known & (THERE | DONE) == 0 {
                        if !is_there {
                            let context =
                                THERE_CONTEXTS[self.orientation][usize::from(known & NEIGHBORS)];
                            is_there = bits.read(&mut self.contexts[usize::from(context)]);
                        }
                        if is_there {
                            self.start(bits, y * self.width + x, place, known, value);
                        }
                    }
                    is_there = false;
                    self.flags[place] &= !DONE;
                }
            }
        }
    }
}

/// Reads all passes. `skipped` is how many bits below the sign are zero everywhere. What is not
/// known about the small bits is taken to be one half. Also tells whether everything was fine.
pub(super) fn decode(
    data: &[u8],
    segments: &[Segment],
    style: Style,
    orientation: usize,
    (width, height): (usize, usize),
    skipped: u32,
) -> (Vec<u32>, bool) {
    let mut passes = Passes {
        samples: vec![0; width * height],
        flags: vec![0; (width + 2) * (height + 2)],
        width,
        height,
        contexts: START,
        orientation,
        is_causal: style.is_causal(),
    };
    let mut is_fine = true;
    let (mut start, mut number) = (0, 0u32);
    for segment in segments {
        let Some(data) = data.get(start..start + segment.size) else {
            return (passes.samples, false);
        };
        start += segment.size;
        let is_plain = style.is_plain() && number >= 10 && number % 3 != 0;
        let mut bits = match is_plain {
            true => Bits::plain(data),
            false => Bits::guessed(data),
        };
        for _ in 0..segment.passes {
            // The first bit has only one pass.
            let plane = skipped + number.div_ceil(3);
            if plane >= 30 {
                return (passes.samples, false);
            }
            let bit = 1 << (30 - plane);
            let value = bit | bit >> 1;
            match number % 3 {
                0 => passes.clean(&mut bits, value),
                1 => passes.spread(&mut bits, value, is_plain),
                _ => passes.refine(&mut bits, bit, is_plain),
            }
            if number % 3 == 0 && style.has_marks() {
                let mark = (0..4).fold(0, |mark, _| {
                    mark << 1 | u32::from(bits.read(&mut passes.contexts[EVEN]))
                });
                is_fine &= mark == 10;
            }
            if style.forgets() {
                passes.contexts = START;
            }
            number += 1;
        }
    }
    (passes.samples, is_fine)
}
