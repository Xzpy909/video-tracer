//! Numbers whose bits take turns with flags that tell where they end, and the arithmetic coder.

/// Reads bits up to some place. Behind it there are only ones, which the format relies on.
#[derive(Clone)]
pub(super) struct Bits<'a> {
    data: &'a [u8],
    /// In bits.
    position: usize,
    end: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            position: 0,
            end: data.len() * 8,
        }
    }

    /// Takes a part of this many bits out.
    pub fn split(&mut self, count: usize) -> Bits<'a> {
        let mut part = self.clone();
        self.position = self.position.saturating_add(count).min(self.end);
        part.end = self.position;
        part
    }

    /// Takes bytes from the start of the next one, or as many as there are.
    pub fn bytes(&mut self, count: usize) -> &'a [u8] {
        self.align();
        let rest = self.data.get(self.position / 8..).unwrap_or(&[]);
        let bytes = &rest[..count.min(rest.len())];
        self.position += 8 * bytes.len();
        bytes
    }

    pub fn align(&mut self) {
        self.position = self.position.next_multiple_of(8);
    }

    /// Whether anything behind the end was taken.
    pub fn is_over(&self) -> bool {
        self.position > self.end
    }

    /// The next 56 bits, with something below them.
    #[inline(always)]
    fn window(&self) -> u64 {
        let byte = self.position / 8;
        let word = match self.data.get(byte..byte + 8) {
            Some(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()),
            None => self.last_word(byte),
        };
        let word = word << (self.position % 8);
        match self.end.saturating_sub(self.position) {
            left @ 0..64 => word | u64::MAX >> left,
            _ => word,
        }
    }

    #[cold]
    fn last_word(&self, byte: usize) -> u64 {
        let mut word = [0xff; 8];
        let rest = self.data.get(byte..).unwrap_or(&[]);
        word[..rest.len()].copy_from_slice(rest);
        u64::from_be_bytes(word)
    }

    /// Takes up to 32 bits.
    pub fn take(&mut self, count: u32) -> u32 {
        let bits = self.window() >> 32 >> (32 - count);
        self.position += count as usize;
        bits as u32
    }

    #[inline(always)]
    pub fn flag(&mut self) -> bool {
        let bit = self.window() >> 63;
        self.position += 1;
        bit != 0
    }

    /// Takes a number from 0 on. Before each bit but the first, which is always 1, there is a 0,
    /// and after the last one a 1.
    #[inline(always)]
    pub fn number(&mut self) -> u32 {
        let mut value = 1u32;
        loop {
            let window = self.window();
            // At every second place there is a flag.
            let zeros = (window & 0xaaaa_aaaa_aaaa_aaaa).leading_zeros().min(56);
            for bit in 0..zeros / 2 {
                value = value << 1 | (window >> (62 - 2 * bit)) as u32 & 1;
            }
            self.position += zeros as usize;
            if zeros < 56 {
                self.position += 1;
                return value.wrapping_sub(1);
            }
        }
    }

    /// Takes a number, which has a sign unless it is 0.
    #[inline(always)]
    pub fn signed(&mut self) -> i32 {
        let value = self.number() as i32;
        match value != 0 && self.flag() {
            true => value.wrapping_neg(),
            false => value,
        }
    }
}

/// How much the probability of a 0 changes, by its upper bits.
const CHANGES: [u16; 256] = [
    0, 2, 5, 8, 11, 15, 20, 24, 29, 35, 41, 47, 53, 60, 67, 74, 82, 89, 97, 106, 114, 123, 132,
    141, 150, 160, 170, 180, 190, 201, 211, 222, 233, 244, 256, 267, 279, 291, 303, 315, 327, 340,
    353, 366, 379, 392, 405, 419, 433, 447, 461, 475, 489, 504, 518, 533, 548, 563, 578, 593, 609,
    624, 640, 656, 672, 688, 705, 721, 738, 754, 771, 788, 805, 822, 840, 857, 875, 892, 910, 928,
    946, 964, 983, 1001, 1020, 1038, 1057, 1076, 1095, 1114, 1133, 1153, 1172, 1192, 1211, 1231,
    1251, 1271, 1291, 1311, 1332, 1352, 1373, 1393, 1414, 1435, 1456, 1477, 1498, 1520, 1541, 1562,
    1584, 1606, 1628, 1649, 1671, 1694, 1716, 1738, 1760, 1783, 1806, 1828, 1851, 1874, 1897, 1920,
    1935, 1942, 1949, 1955, 1961, 1968, 1974, 1980, 1985, 1991, 1996, 2001, 2006, 2011, 2016, 2021,
    2025, 2029, 2033, 2037, 2040, 2044, 2047, 2050, 2053, 2056, 2058, 2061, 2063, 2065, 2066, 2068,
    2069, 2070, 2071, 2072, 2072, 2072, 2072, 2072, 2072, 2071, 2070, 2069, 2068, 2066, 2065, 2063,
    2060, 2058, 2055, 2052, 2049, 2045, 2042, 2038, 2033, 2029, 2024, 2019, 2013, 2008, 2002, 1996,
    1989, 1982, 1975, 1968, 1960, 1952, 1943, 1934, 1925, 1916, 1906, 1896, 1885, 1874, 1863, 1851,
    1839, 1827, 1814, 1800, 1786, 1772, 1757, 1742, 1727, 1710, 1694, 1676, 1659, 1640, 1622, 1602,
    1582, 1561, 1540, 1518, 1495, 1471, 1447, 1422, 1396, 1369, 1341, 1312, 1282, 1251, 1219, 1186,
    1151, 1114, 1077, 1037, 995, 952, 906, 857, 805, 750, 690, 625, 553, 471, 376, 255,
];

/// Places of the probabilities, by what they are for. Data of other kinds than coefficients starts
/// a coder of its own, so the places there can be the same.
pub(super) mod place {
    /// Whether a coefficient is 0. 1 is added if those around it are, and 2 if the one in the next
    /// smaller band is not.
    pub const FIRST: usize = 0;
    /// Whether a number goes on, after the first time. The place depends on how often that was
    /// asked, and on the band before.
    pub const AFTER_ZERO: usize = 4;
    pub const AFTER_OTHER: usize = 9;
    pub const DATA: usize = 14;
    /// The sign, in the middle of three for the sign next to it.
    pub const SIGN: usize = 16;
    pub const EMPTY: usize = 18;
    pub const QUANT: usize = 19;
    pub const QUANT_DATA: usize = 20;
    pub const COUNT: usize = 22;

    pub const SPLIT: usize = 7;
    pub const VECTOR: usize = 4;
    pub const COLOR: usize = 7;
}

/// The arithmetic coder. It gives bits that are more or less likely to be 0.
pub(super) struct Coder<'a> {
    rest: &'a [u8],
    low: u32,
    range: u32,
    /// The number of bits that `low` lacks, minus 16.
    missing: i32,
    /// How often there was nothing left.
    overruns: u32,
    chances: [u16; place::COUNT],
    has_overflow: bool,
    /// Makes the data up instead.
    #[cfg(test)]
    maker: Option<super::random::Maker>,
}

impl<'a> Coder<'a> {
    pub fn new(data: &'a [u8]) -> Coder<'a> {
        let mut coder = Coder {
            rest: data,
            low: 0,
            range: 0xffff,
            missing: -16,
            overruns: 0,
            chances: [0x8000; place::COUNT],
            has_overflow: false,
            #[cfg(test)]
            maker: super::random::Maker::next(),
        };
        coder.low = coder.word() << 16;
        coder.low |= coder.word();
        coder.overruns = 0;
        coder
    }

    fn word(&mut self) -> u32 {
        let word = match *self.rest {
            [first, second, ..] => [first, second],
            [first] => [first, 0xff],
            [] => [0xff; 2],
        };
        if self.rest.len() < 2 {
            self.overruns += 1;
        }
        self.rest = self.rest.get(2..).unwrap_or(&[]);
        u16::from_be_bytes(word).into()
    }

    pub fn is_damaged(&self) -> bool {
        self.overruns > 4 || self.has_overflow
    }

    #[inline(always)]
    pub fn flag(&mut self, place: usize) -> bool {
        #[cfg(test)]
        if let Some(maker) = &mut self.maker {
            self.low = maker.low(place, self.range, self.chances[place]);
        }
        let chance = self.chances[place];
        let zeros = (self.range * u32::from(chance)) >> 16;
        let bit = self.low >> 16 >= zeros;
        let index = usize::from(chance >> 8);
        if bit {
            self.low -= zeros << 16;
            self.range -= zeros;
            self.chances[place] = chance - CHANGES[index];
        } else {
            self.range = zeros;
            self.chances[place] = chance + CHANGES[255 - index];
        }
        let shift = ((self.range as u16).wrapping_sub(1).leading_zeros()).saturating_sub(1);
        self.low <<= shift;
        self.range <<= shift;
        self.missing += shift as i32;
        #[cfg(test)]
        if let Some(maker) = &mut self.maker {
            maker.write(bit, zeros, shift);
            return bit;
        }
        if self.missing >= 0 {
            self.low = self.low.wrapping_add(self.word() << self.missing);
            self.missing -= 16;
        }
        bit
    }

    /// A number from 0 on. `first` has the chance that it is 0, and `next` gives the place for each
    /// later flag.
    #[inline(always)]
    pub fn number(&mut self, first: usize, next: impl Fn(usize) -> usize, data: usize) -> u32 {
        let (mut value, mut place) = (1u32, first);
        while !self.flag(place) {
            if value >= 1 << 30 {
                self.has_overflow = true;
                return 0;
            }
            value = value << 1 | u32::from(self.flag(data));
            place = next(place);
        }
        value - 1
    }

    pub fn signed(&mut self, first: usize, next: impl Fn(usize) -> usize, data: usize) -> i32 {
        let value = self.number(first, next, data) as i32;
        match value != 0 && self.flag(data + 1) {
            true => -value,
            false => value,
        }
    }
}

/// The next place for numbers that go through those after zero.
pub(super) fn next(place: usize) -> usize {
    (place + 1).min(place::AFTER_ZERO + 4)
}
