//! Codes that are made from probabilities.

use super::range::Tree;

/// What the codes stand for in each tree.
pub const TOKENS: usize = 12;

/// Makes the shortest codes for the results of a tree. `symbol` tells which one of the
/// `count` symbols a result is. Each code comes with its length and its symbol.
pub fn codes(
    tree: &Tree,
    probabilities: &[u8],
    count: usize,
    symbol: impl Fn(usize) -> usize,
) -> Vec<(u32, u8, u16)> {
    // How often each symbol comes, in parts of 256.
    let mut weights = [0; TOKENS];
    let mut nodes = [0; TOKENS];
    nodes[0] = 256;
    for (node, (children, &probability)) in tree.iter().zip(probabilities).enumerate() {
        let probability = u32::from(probability);
        for (&child, part) in children.iter().zip([probability, 255 - probability]) {
            let weight = ((nodes[node] * part) >> 8).max(1);
            match usize::try_from(child) {
                Ok(child) => nodes[child] = weight,
                Err(_) => weights[symbol(!child as usize)] = weight,
            }
        }
    }

    // Puts the two rarest ones together until there is only one.
    let mut queue: Vec<(u32, usize)> = (0..count).map(|i| (weights[i], i)).collect();
    queue.sort_by_key(|&(weight, symbol)| (weight, usize::MAX - symbol));
    let mut pairs = Vec::with_capacity(count);
    while let [first, second, ..] = queue[..] {
        let weight = first.0 + second.0;
        queue.drain(..2);
        let place = queue.partition_point(|other| other.0 < weight);
        queue.insert(place, (weight, count + pairs.len()));
        pairs.push([first.1, second.1]);
    }

    let mut codes = Vec::with_capacity(count);
    let mut open = vec![(0, 0, queue[0].1)];
    while let Some((code, length, index)) = open.pop() {
        match index.checked_sub(count) {
            None => codes.push((code, length, index as u16)),
            Some(pair) => {
                for (bit, index) in (0..).zip(pairs[pair]) {
                    open.push((code << 1 | bit, length + 1, index));
                }
            }
        }
    }
    codes
}
