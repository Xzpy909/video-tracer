//! How DXV packs textures with one or two planes. Each block of a plane has eight bytes. The first
//! two are shades, and the others tell which pixel has which shade. Operations tell where the
//! shades and both halves of the others come from, and they are packed on their own.

use super::Numbers;
use crate::error::{Error, Result};

const TOO_FAR: Error = Error::Invalid("a repetition starts too early");
const INVALID: Error = Error::Invalid("the codes for operations");

/// How many bits the state has that operations are read with.
const STATE_BITS: u32 = 10;
const STATES: usize = 1 << STATE_BITS;

/// What a state stands for: the operation, and how the next state is found.
#[derive(Clone, Copy, Default)]
struct State {
    operation: u8,
    more_bits: u32,
    next: usize,
}

/// Reads how many states each operation has.
fn read_counts(data: &mut Numbers) -> Result<Vec<usize>> {
    // Smaller numbers are enough when only a few states are left.
    let mut size = STATE_BITS;
    let mut left = STATES;
    let all = data.0;
    let mut bits = data.long()? >> 2;
    let mut bits_left = 30;
    let mut counts = Vec::new();
    while left > 0 {
        let count = bits as usize & ((1 << size) - 1);
        bits >>= size;
        bits_left -= size;
        left = left.checked_sub(count).ok_or(INVALID)?;
        if counts.len() == 256 {
            return Err(INVALID);
        }
        counts.push(count);
        if bits_left < 16 {
            bits |= u32::from(data.word()?) << bits_left;
            bits_left += 16;
        }
        if left < 1 << (size.max(1) - 1) {
            size = size.saturating_sub(1);
        }
    }
    if bits_left >= 16 {
        // Nothing of the last two bytes was used.
        data.0 = &all[all.len() - data.0.len() - 2..];
    }
    Ok(counts)
}

/// Spreads the operations over the states.
fn spread(counts: &[usize]) -> Result<Vec<State>> {
    let mut states = vec![State::default(); STATES];
    let all = counts.iter().enumerate();
    let all = all.flat_map(|(operation, &count)| std::iter::repeat_n(operation as u8, count));
    let mut at = 0;
    for operation in all {
        states[at].operation = operation;
        at = (at + STATES - 383) % STATES;
    }
    let mut counts = counts.to_vec();
    for state in &mut states {
        let count = &mut counts[usize::from(state.operation)];
        state.more_bits = STATE_BITS.checked_sub(count.ilog2()).ok_or(INVALID)?;
        state.next = (*count << state.more_bits) - STATES;
        *count += 1;
    }
    Ok(states)
}

/// Takes bits from the end of some data.
struct Backwards<'a> {
    data: &'a [u8],
    /// How many bits are left.
    left: usize,
}

impl Backwards<'_> {
    fn take(&mut self, count: u32) -> Result<usize> {
        self.left = self
            .left
            .checked_sub(count as usize)
            .ok_or(Error::UnexpectedEnd)?;
        let bytes = self.data[self.left / 8..].iter().take(4).rev();
        let bits = bytes.fold(0, |bits, &byte| bits << 8 | usize::from(byte));
        Ok(bits >> (self.left % 8) & ((1 << count) - 1))
    }
}

/// Reads the operations.
pub(super) fn read_operations(data: &mut Numbers, count: usize) -> Result<Vec<u8>> {
    let &first = data.0.first().ok_or(Error::UnexpectedEnd)?;
    match first & 3 {
        0 => {
            data.byte()?;
            return Ok(data.take(count)?.to_vec());
        }
        1 => {
            data.byte()?;
            return Ok(vec![data.byte()?; count]);
        }
        _ => {}
    }
    let states = spread(&read_counts(data)?)?;
    // This size counts its own four bytes too.
    let Some(size) = data.0.first_chunk() else {
        return Err(Error::UnexpectedEnd);
    };
    let bits = u32::from_le_bytes(*size) as usize;
    let packed = data.take(bits.div_ceil(8))?;
    let mut bits = Backwards {
        data: packed,
        left: bits,
    };
    let mut state = states[bits.take(STATE_BITS)?];
    let mut operations = Vec::with_capacity(count);
    for _ in 0..count {
        operations.push(state.operation);
        // After the last operation nothing has to be there.
        let more = bits.take(state.more_bits);
        if operations.len() < count {
            state = states[state.next + more?];
        }
    }
    Ok(operations)
}

fn hash(bytes: &[u8]) -> usize {
    let bytes = bytes.iter().rev();
    let value = bytes.fold(0, |value, &byte| value << 8 | u32::from(byte));
    (value.wrapping_mul(0x9e37_79b1) >> 24) as usize
}

/// One plane of a texture.
pub(super) struct Plane {
    operations: std::vec::IntoIter<u8>,
    /// How many blocks are still the same as the one before.
    same: usize,
    /// The last places with certain shades, and with certain first halves of the rest.
    pub(super) shades: [Option<usize>; 256],
    pub(super) halves: [Option<usize>; 256],
    /// From one block of this plane to the next.
    step: usize,
}

impl Plane {
    pub(super) fn new(operations: Vec<u8>, step: usize) -> Plane {
        Plane {
            operations: operations.into_iter(),
            same: 0,
            shades: [None; 256],
            halves: [None; 256],
            step,
        }
    }

    /// Adds a block to the texture, and remembers where it is.
    pub(super) fn add(&mut self, output: &mut Vec<u8>, block: [u8; 8]) {
        let at = output.len();
        self.shades[hash(&block[..2])] = Some(at);
        self.halves[hash(&block[2..5])] = Some(at + 2);
        output.extend(block);
    }

    pub(super) fn read_block(&mut self, data: &mut Numbers, output: &mut Vec<u8>) -> Result<()> {
        let block = |output: &[u8], distance: usize| {
            let at = output.len().checked_sub(distance).ok_or(TOO_FAR)?;
            Ok::<[u8; 8], Error>(*output[at..].first_chunk().ok_or(TOO_FAR)?)
        };
        let before = block(output, self.step)?;
        let mut operation = 1;
        if self.same > 0 {
            self.same -= 1;
        } else {
            operation = self.operations.next().ok_or(Error::UnexpectedEnd)?;
            if operation == 0 {
                self.same = data.length()? + 3;
                operation = 1;
            }
        }
        let far = |data: &mut Numbers, output: &[u8]| {
            let distance = self.step * (usize::from(data.word()?) + 1);
            block(output, distance)
        };
        let found = |data: &mut Numbers, table: &[Option<usize>; 256]| {
            table[usize::from(data.byte()?)].ok_or(Error::Invalid("nothing to repeat"))
        };
        let new = match operation {
            1 => before,
            2 => far(data, output)?,
            3..18 => {
                // First comes where everything is, and then what is new.
                let shades = match (operation - 3) / 5 {
                    0 => None,
                    1 => {
                        let at = found(data, &self.shades)?;
                        Some([output[at], output[at + 1]])
                    }
                    _ => Some([before[0], before[1]]),
                };
                let (mut rest, mut halves) = (None, [None; 2]);
                let which = (operation - 3) % 5;
                for (index, half) in halves.iter_mut().enumerate() {
                    if which & 1 << index > 0 && which < 4 {
                        *half = Some(found(data, &self.halves)?);
                    }
                }
                if which == 4 {
                    rest = Some(far(data, output)?);
                }
                let [a, b] = shades.map_or_else(|| data.array(), Ok)?;
                let mut new = [a, b, 0, 0, 0, 0, 0, 0];
                match rest {
                    Some(rest) => new[2..].copy_from_slice(&rest[2..]),
                    None => {
                        for (half, to) in halves.into_iter().zip(new[2..].as_chunks_mut().0) {
                            *to = match half {
                                Some(at) => *output[at..].first_chunk::<3>().unwrap(),
                                None => data.array()?,
                            };
                        }
                    }
                }
                new
            }
            _ => return Err(Error::Invalid("there is no such operation")),
        };
        self.add(output, new);
        Ok(())
    }
}

/// Unpacks a texture with `COUNT` planes that take turns.
fn read<const COUNT: usize>(data: &mut Numbers, size: usize) -> (Vec<u8>, Result<()>) {
    let mut output = Vec::with_capacity(size);
    let result = read_into::<COUNT>(data, size, &mut output);
    (output, result)
}

fn read_into<const COUNT: usize>(
    data: &mut Numbers,
    size: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    let most = size / 8;
    let mut operations = *data;
    let start = data.long()? as usize;
    let mut counts = [0; COUNT];
    for count in &mut counts {
        *count = data.long()? as usize;
    }
    if start < 4 * (COUNT + 1) || counts.iter().any(|&count| count > most) {
        return Err(Error::Invalid("the operations"));
    }
    operations.take(start)?;
    let mut planes = Vec::new();
    for count in counts {
        planes.push(Plane::new(
            read_operations(&mut operations, count)?,
            8 * COUNT,
        ));
    }
    // The next texture comes after the operations.
    let mut own = std::mem::replace(data, operations);
    if size == 0 {
        return Ok(());
    }
    for plane in &mut planes {
        let block = own.array()?;
        plane.add(output, block);
    }
    while output.len() < size {
        for plane in &mut planes {
            plane.read_block(&mut own, output)?;
        }
    }
    Ok(())
}

pub fn read_single(data: &mut Numbers, size: usize) -> (Vec<u8>, Result<()>) {
    read::<1>(data, size)
}

pub fn read_pair(data: &mut Numbers, size: usize) -> (Vec<u8>, Result<()>) {
    read::<2>(data, size)
}
