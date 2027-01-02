//! The codes of bytes, which are made from their lengths in a way of their own.

use crate::error::{Error, Result};
use crate::inflate::Bits;

const INVALID: Error = Error::Invalid("the codes of the bytes");
/// Where the nodes inside the tree start. The first one is where all codes start.
const ROOT: usize = 256;
const NOTHING: usize = usize::MAX;

/// The code of each byte, with the first bit as the lowest one.
pub(super) fn make_codes(lengths: &[u8; 256]) -> Result<[u32; 256]> {
    let with = |length: u8| (0..256).filter(move |&byte| lengths[byte] == length);
    let mut children = [[NOTHING; 2]; 512];
    // Nodes that lack children, the last one comes first.
    let mut open = vec![ROOT];
    // The next one that was not used. They are taken from the end.
    let mut next = 511;
    let mut is_full = false;
    for length in 1..32 {
        for byte in with(length) {
            add(&mut children, &mut open, byte)?;
        }
        let mut new = Vec::new();
        while !open.is_empty() {
            add(&mut children, &mut open, next)?;
            new.push(next);
            if next == ROOT + 1 {
                is_full = true;
                break;
            }
            next -= 1;
        }
        if is_full {
            break;
        }
        open = new;
    }

    let mut codes = [0; 256];
    let mut nodes = vec![(ROOT, 0, 0)];
    while let Some((node, code, length)) = nodes.pop() {
        if node < ROOT {
            codes[node] = code;
        } else if length < 32 {
            for (bit, &child) in children[node].iter().enumerate() {
                if child != NOTHING {
                    nodes.push((child, code | (bit as u32) << length, length + 1));
                }
            }
        }
    }
    Ok(codes)
}

/// Puts a node or byte below the last open one.
fn add(children: &mut [[usize; 2]; 512], open: &mut Vec<usize>, child: usize) -> Result<()> {
    let node = *open.last().ok_or(INVALID)?;
    if children[node][0] == NOTHING {
        children[node][0] = child;
    } else {
        children[node][1] = child;
        open.pop();
    }
    Ok(())
}

/// How many bits are looked up at once.
const QUICK_BITS: usize = 10;

/// Finds bytes by their codes.
struct Table {
    /// The byte and the length of its code for the next bits, or 0 if the code is longer.
    quick: Vec<(u8, u8)>,
    /// The codes that are longer, with their lengths and bytes.
    long: Vec<(u32, u32, u8)>,
}

impl Table {
    fn new(lengths: &[u8; 256]) -> Result<Table> {
        let codes = make_codes(lengths)?;
        let mut table = Table {
            quick: vec![(0, 0); 1 << QUICK_BITS],
            long: Vec::new(),
        };
        for (byte, (&code, &length)) in codes.iter().zip(lengths).enumerate() {
            match usize::from(length) {
                0 => {}
                1..=QUICK_BITS => {
                    let places = table.quick.iter_mut().skip(code as usize);
                    for place in places.step_by(1 << length) {
                        if place.1 != 0 {
                            return Err(INVALID);
                        }
                        *place = (byte as u8, length);
                    }
                }
                _ => table.long.push((code, length.into(), byte as u8)),
            }
        }
        table.long.sort_by_key(|&(_, length, _)| length);
        Ok(table)
    }

    #[inline(always)]
    fn read(&self, bits: &mut Bits) -> Result<u8> {
        let next = bits.peek(16) as u32;
        let (byte, length) = self.quick[next as usize & ((1 << QUICK_BITS) - 1)];
        if length > 0 {
            bits.number(length.into())?;
            return Ok(byte);
        }
        let (mut code, mut count) = (bits.number(QUICK_BITS as u32)? as u32, QUICK_BITS as u32);
        for &(own, length, byte) in &self.long {
            while count < length {
                code |= (bits.number(1)? as u32) << count;
                count += 1;
            }
            if code == own {
                return Ok(byte);
            }
        }
        Err(INVALID)
    }
}

/// Unpacks up to `most` bytes, and returns as many as there are.
pub(super) fn unpack(data: &[u8], most: usize) -> Result<Vec<u8>> {
    let mut bits = Bits::new(data);
    let size = bits.number(16)? | bits.number(16)? << 16;
    if size > most {
        return Err(Error::Invalid("the size of the packed data"));
    }
    let has_list = bits.bit()?;
    let count = 4 + bits.number(1)? as u32;
    let mut lengths = [0; 256];
    if has_list {
        let mut list = [0; 8];
        let used = bits.number(3)?;
        for length in &mut list[..=used] {
            *length = bits.number(count)? as u8;
        }
        for length in &mut lengths {
            *length = list[bits.number(3)?];
        }
    } else {
        for length in &mut lengths {
            *length = bits.number(count)? as u8;
        }
    }
    let table = Table::new(&lengths)?;
    let mut output = Vec::with_capacity(size.min(8 * data.len()));
    while output.len() < size && bits.left() > 0 {
        output.push(table.read(&mut bits)?);
    }
    Ok(output)
}
