//! The range coder. It codes bits, each with a state that tells how likely a 1 is.

/// The states of a number: one for each place where a bit can be.
pub(crate) type States = [u8; 32];

/// The state where 0 and 1 are as likely.
pub(crate) const EVEN: u8 = 128;

/// The next state after a 0 and after a 1.
#[derive(Clone)]
pub(crate) struct Transitions([[u8; 256]; 2]);

impl Default for Transitions {
    /// The table that is used unless a video has its own: with each bit a state goes 5%
    /// of the way that is left.
    fn default() -> Transitions {
        const ONE: i64 = 1 << 32;
        const FACTOR: i64 = ONE / 20;
        const LAST: i64 = 256 - 8;
        let closer = |p: i64| p + (((ONE - p) * FACTOR + ONE / 2) >> 32);
        let state = |p: i64| (256 * p + ONE / 2) >> 32;
        let mut after_one = [0u8; 256];
        let mut p = ONE / 2;
        let mut last = 0;
        for _ in 0..128 {
            let next = state(p).max(last + 1);
            if last > 0 && last < 256 && next <= LAST {
                after_one[last as usize] = next as u8;
            }
            p = closer(p);
            last = next;
        }
        for i in 256 - LAST..=LAST {
            if after_one[i as usize] == 0 {
                let next = state(closer((i * ONE + 128) >> 8));
                after_one[i as usize] = next.max(i + 1).min(LAST) as u8;
            }
        }
        Transitions::new(after_one)
    }
}

impl Transitions {
    /// Zeros work in the same way as ones, but with everything turned around.
    fn new(after_one: [u8; 256]) -> Transitions {
        let mut after_zero = [0; 256];
        for i in 1..256 {
            after_zero[256 - i] = after_one[i].wrapping_neg();
        }
        Transitions([after_zero, after_one])
    }

    /// For writing streams in tests.
    #[cfg(test)]
    pub fn after(&self, state: u8, bit: bool) -> u8 {
        self.0[usize::from(bit)][usize::from(state)]
    }

    /// Reads how a table differs from the default one.
    pub fn read(coder: &mut RangeCoder, states: &mut States) -> Transitions {
        let Transitions([_, mut after_one]) = Transitions::default();
        for next in &mut after_one[1..] {
            *next = next.wrapping_add(coder.signed(states) as u8);
        }
        Transitions::new(after_one)
    }
}

#[derive(Clone)]
pub(crate) struct RangeCoder<'a> {
    data: &'a [u8],
    /// The place of the next byte.
    at: usize,
    low: u32,
    range: u32,
    /// How many bytes were taken after the end.
    missing: u32,
    pub transitions: &'a Transitions,
}

impl<'a> RangeCoder<'a> {
    pub fn new(data: &'a [u8], transitions: &'a Transitions) -> RangeCoder<'a> {
        let byte = |at: usize| u32::from(data.get(at).copied().unwrap_or(0));
        let low = byte(0) << 8 | byte(1);
        RangeCoder {
            // Such a start says that there is nothing more.
            data: if low >= 0xff00 {
                &data[..data.len().min(2)]
            } else {
                data
            },
            at: 2,
            low: low.min(0xff00),
            range: 0xff00,
            missing: 0,
            transitions,
        }
    }

    /// Ends the data earlier. What was taken already does not change.
    pub fn shorten(&mut self, length: usize) {
        self.data = &self.data[..length.min(self.data.len())];
    }

    #[inline(always)]
    pub fn bit(&mut self, state: &mut u8) -> bool {
        let ones = (self.range * u32::from(*state)) >> 8;
        self.range -= ones;
        let bit = self.low >= self.range;
        if bit {
            self.low -= self.range;
            self.range = ones;
        }
        *state = self.transitions.0[usize::from(bit)][usize::from(*state)];
        if self.range < 0x100 {
            self.range <<= 8;
            self.low <<= 8;
            match self.data.get(self.at) {
                Some(&byte) => {
                    self.low |= u32::from(byte);
                    self.at += 1;
                }
                None => self.missing = self.missing.saturating_add(1),
            }
        }
        bit
    }

    /// Reads how many bits a number has, then these, and then the sign.
    #[inline(always)]
    fn number(&mut self, states: &mut States, has_sign: bool) -> i32 {
        if self.bit(&mut states[0]) {
            return 0;
        }
        let mut length = 0;
        while self.bit(&mut states[1 + length.min(9)]) {
            length += 1;
            if length > 31 {
                // Only damaged data has such numbers.
                self.missing = u32::MAX;
                return 0;
            }
        }
        let mut value = 1u32;
        for place in (0..length).rev() {
            value = value << 1 | u32::from(self.bit(&mut states[22 + place.min(9)]));
        }
        let value = value as i32;
        match has_sign && self.bit(&mut states[11 + length.min(10)]) {
            true => value.wrapping_neg(),
            false => value,
        }
    }

    /// Reads a number that is not negative, unless it is far too large.
    pub fn unsigned(&mut self, states: &mut States) -> u32 {
        self.number(states, false) as u32
    }

    #[inline(always)]
    pub fn signed(&mut self, states: &mut States) -> i32 {
        self.number(states, true)
    }

    /// Whether more was taken than there is. The end of the data can be left out as long as
    /// it is all zeros.
    pub fn is_past_end(&self) -> bool {
        self.missing > 2
    }

    /// The number of bytes that were taken.
    pub fn position(&self) -> usize {
        self.at
    }
}
