//! Finds start codes, which many formats divide their streams with: the bytes 0,
//! 0 and 1, and then one that tells what follows.

/// A part of a stream from one start code to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Section<'a> {
    pub code: u8,
    /// What comes after the start code.
    pub data: &'a [u8],
    /// Where the start code is.
    pub start: usize,
}

/// Where the next start code is.
fn find(data: &[u8], mut from: usize) -> Option<usize> {
    // The third byte tells how far to go at least.
    loop {
        match *data.get(from + 2)? {
            0 => from += 1,
            1 if data[from] == 0 && data[from + 1] == 0 => return Some(from),
            _ => from += 3,
        }
    }
}

/// Goes through all start codes. What is before the first one is left out.
pub(crate) fn sections(data: &[u8]) -> impl Iterator<Item = Section<'_>> {
    let mut next = find(data, 0);
    std::iter::from_fn(move || {
        let start = next?;
        let code = *data.get(start + 3)?;
        next = find(data, start + 4);
        let end = next.unwrap_or(data.len());
        Some(Section {
            code,
            data: &data[start + 4..end],
            start,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_start_codes() {
        let data = [9, 0, 0, 1, 5, 7, 8, 0, 0, 0, 1, 6, 0, 0, 1, 7, 1, 0, 0, 1];
        let found: Vec<_> = sections(&data).map(|s| (s.code, s.data, s.start)).collect();
        assert_eq!(found, [(5, &[7, 8, 0][..], 1), (6, &[], 8), (7, &[1], 12)]);
        assert_eq!(sections(&[0, 0]).count(), 0);
    }
}
