//! The Main profile can change the range of samples when a picture is shown.

use crate::avs::residue::read_number;
use crate::bits::BitReader;
use crate::error::{Error, Result};
use crate::evc::ChromaTable;
use crate::picture::{Picture, Sample};

/// How the range changes. Scales have 9 bits after the point.
#[derive(Debug, Clone)]
pub struct Range {
    /// Where parts of the range start, before the video was encoded. The last one is the end.
    starts: Vec<i32>,
    /// How much each part was stretched.
    scales: Vec<i32>,
    chroma: [i32; 2],
    /// The quantizer that the scales for chroma depend on.
    quantizer: i32,
}

const ERROR: Error = Error::Invalid("the change of the range");

impl Range {
    pub fn parse(bits: &mut BitReader, depth: u32) -> Result<Range> {
        if (bits.take(4), bits.take(4)) != (4, 9) {
            return Err(ERROR);
        }
        let count = read_number(bits)? as usize + 1;
        if count > 32 {
            return Err(ERROR);
        }
        let is_even = bits.flag();
        let more = depth.saturating_sub(10);
        let mut start = bits.take(10) as i32;
        let mut starts = vec![start << more];
        let mut step = 0;
        for number in 0..count {
            if !is_even || number == 0 {
                step = bits.take(10) as i32;
            }
            start += step;
            starts.push(start << more);
        }
        let scales: Vec<_> = (0..count).map(|_| bits.take(13) as i32).collect();
        let chroma = [0; 2].map(|_| bits.take(13) as i32);
        let quantizer = read_number(bits)? as i32;
        bits.check()?;
        let is_bad = |scale: &i32| !(1..4 << 9).contains(scale);
        if scales.iter().chain(&chroma).any(is_bad) || quantizer > 58 || starts[0] == starts[1] {
            return Err(ERROR);
        }
        Ok(Range {
            starts,
            scales,
            chroma,
            quantizer,
        })
    }

    /// Makes the tables for a video.
    pub fn tables(&self, chroma: [&ChromaTable; 2], depth: u32) -> Result<Tables> {
        let count = self.scales.len();
        // Where the parts are in the video.
        let mut ends = vec![0];
        for (pair, scale) in self.starts.windows(2).zip(&self.scales) {
            ends.push(ends[ends.len() - 1] + (pair[1] - pair[0]) * scale);
        }
        let inverse = self
            .scales
            .iter()
            .map(|scale| ((1 << 18) + scale / 2) / scale);
        let inverse: Vec<i32> = inverse.collect();
        let offset = |part: usize| {
            let end = ends[part + 1].wrapping_mul(inverse[part]);
            let start = self.starts[part + 1].wrapping_shl(18);
            start.wrapping_sub(end).wrapping_add(1 << 8) >> 9
        };
        let offsets: Vec<i32> = (0..count).map(offset).collect();
        let ends: Vec<i32> = ends.iter().map(|end| (end + (1 << 8)) >> 9).collect();
        let most = (1 << depth) - 1;
        let values = 0..=most;
        let part = |ends: &[i32], value: i32| {
            let part = ends[1..].iter().position(|end| value < *end);
            part.unwrap_or(ends.len() - 2)
        };
        let luma = values.clone().map(|value| {
            let part = part(&ends, value);
            let value = value.wrapping_mul(inverse[part]);
            let value = offsets[part].wrapping_add(value).wrapping_add(1 << 8) >> 9;
            value.clamp(0, most) as u16
        });
        let luma = luma.collect();
        // Scales for chroma go from the middle of one part to that of the next one.
        let mut middles = vec![0];
        middles.extend(ends.windows(2).map(|pair| (pair[0] + pair[1]) / 2));
        let mut tables = [Vec::new(), Vec::new()];
        for (number, table) in tables.iter_mut().enumerate() {
            let inverse = self.scales.iter().map(|scale| {
                let scale = self.chroma_scale(*scale, number, chroma[number], depth);
                match scale {
                    1.. => Ok(((1 << 18) + scale / 2) / scale),
                    _ => Err(ERROR),
                }
            });
            let inverse = inverse.collect::<Result<Vec<i32>>>()?;
            let mut slopes = vec![0; count + 1];
            for part in 1..count {
                let length = middles[part + 1] - middles[part];
                let rise = inverse[part] - inverse[part - 1];
                if length == 0 {
                    return Err(ERROR);
                }
                slopes[part] = ((rise << depth) + (length >> 1)) / length;
            }
            // There is one more part, so that the last one starts at the last middle.
            let mut bounds = middles.clone();
            bounds.push(i32::MAX);
            let scales = values.clone().map(|value| {
                let part = part(&bounds, value);
                let more = slopes[part].wrapping_mul(value - middles[part]);
                let more = more.wrapping_add(1 << (depth - 1)) >> depth;
                inverse[part.saturating_sub(1)].wrapping_add(more)
            });
            *table = scales.collect();
        }
        Ok(Tables {
            luma,
            chroma: tables,
        })
    }

    /// Chroma was stretched as luma, but for what its other quantizer makes up for.
    fn chroma_scale(&self, luma: i32, plane: usize, table: &ChromaTable, depth: u32) -> i32 {
        let scale = self.chroma[plane];
        if self.quantizer == 58 {
            return scale;
        }
        let scale = scale * luma;
        let look_up = |quantizer| table.get(quantizer);
        let first = self.quantizer - look_up(self.quantizer);
        let rounded = (scale + (1 << 8)) >> 9;
        let place = POWERS[1..].iter().position(|power| rounded < *power);
        let place = place.unwrap_or(POWERS.len() - 2).min(POWERS.len() - 2);
        let mut whole = 2 * place as i32 - 60;
        let mut fraction = 0;
        let rest = rounded - POWERS[place];
        if rest == 0 {
            whole -= 1;
        } else {
            let value = 512 * (rest << 1) / (POWERS[place + 1] - POWERS[place]);
            whole += value / 512;
            fraction = 512 - value % 512;
        }
        let quantizer = self.quantizer - whole;
        let least = -6 * (depth as i32 - 8);
        let [low, high] = [quantizer, quantizer + 1].map(|value| look_up(value.clamp(least, 57)));
        let change = (high - low) * fraction;
        let mut shift = quantizer - low - (change >> 9) - first;
        let mut fraction = fraction - change % 512;
        if fraction < 0 {
            shift -= 1;
            fraction += 512;
        }
        let step = |shift: i32| STEPS[(shift.clamp(-12, 12) + 12) as usize];
        let rise = match shift {
            0.. => step(shift + 1) - step(shift),
            _ => step(shift) - step(shift - 1),
        };
        let factor = step(shift) + ((rise * fraction + (1 << 8)) >> 9);
        (scale.wrapping_mul(factor).wrapping_add(1 << 17)) >> 18
    }
}

/// Powers of two in steps of a third.
const POWERS: [i32; 55] = [
    0, 1, 1, 1, 1, 1, 2, 2, 3, 4, 4, 6, 7, 9, 11, 14, 18, 23, 29, 36, 45, 57, 72, 91, 114, 144,
    181, 228, 287, 362, 456, 575, 724, 912, 1149, 1448, 1825, 2299, 2896, 3649, 4598, 5793, 7298,
    9195, 11585, 14596, 18390, 23170, 29193, 36781, 46341, 58386, 73562, 92682, 116772,
];

/// Powers of two in steps of a sixth, from a quarter to four.
const STEPS: [i32; 25] = [
    128, 144, 161, 181, 203, 228, 256, 287, 322, 362, 406, 456, 512, 574, 645, 724, 812, 912, 1024,
    1149, 1290, 1448, 1625, 1825, 2048,
];

/// New values for luma, and how much chroma is scaled by luma at the same place.
pub struct Tables {
    luma: Vec<u16>,
    chroma: [Vec<i32>; 2],
}

/// Returns the picture as it is shown.
pub fn apply<S: Sample>(picture: &Picture<S>, tables: &Tables, depth: u32) -> Picture<S> {
    let mut shown = picture.clone();
    let luma = &picture.planes[0];
    for sample in &mut shown.planes[0].samples {
        *sample = S::from_word(tables.luma[usize::from(sample.to_word())]);
    }
    let gray = 1 << (depth - 1);
    for (plane, scales) in shown.planes[1..].iter_mut().zip(&tables.chroma) {
        let rows = plane.samples.chunks_exact_mut(plane.width);
        for (row, luma) in rows.zip(luma.samples.chunks_exact(luma.width).step_by(2)) {
            for (sample, luma) in row.iter_mut().zip(luma.iter().step_by(2)) {
                let value = i32::from(sample.to_word()) - gray;
                let scale = scales[usize::from(luma.to_word())];
                let size = (value.abs().wrapping_mul(scale)).wrapping_add(1 << 8) >> 9;
                let value = gray + if value < 0 { -size } else { size };
                *sample = S::from_word(value.clamp(0, 2 * gray - 1) as u16);
            }
        }
    }
    shown
}
