//! Writes headers with random contents, and random data behind them. Any data has a meaning, but
//! some of it asks for what is not there, and then other data is tried.

use std::fs;
use std::process::Command;

use crate::ffv1::range::{EVEN, States, Transitions};
use crate::random::{Random, avi, compare, decode_avi, ffmpeg, for_each_seed};
use crate::{Codec, Decoder};

/// Writes bits with a range coder.
struct Writer {
    bytes: Vec<u8>,
    low: u32,
    range: u32,
    transitions: Transitions,
    states: States,
}

impl Writer {
    fn new(states: States) -> Writer {
        Writer {
            bytes: Vec::new(),
            low: 0,
            range: 0xff00,
            transitions: Transitions::default(),
            states,
        }
    }

    fn bit(&mut self, index: usize, bit: bool) {
        let state = self.states[index];
        self.states[index] = self.transitions.after(state, bit);
        self.code(state, bit);
    }

    fn code(&mut self, state: u8, bit: bool) {
        let ones = (self.range * u32::from(state)) >> 8;
        if bit {
            self.low += self.range - ones;
            self.range = ones;
        } else {
            self.range -= ones;
        }
        if self.low > 0xffff {
            self.low -= 0x10000;
            for byte in self.bytes.iter_mut().rev() {
                *byte = byte.wrapping_add(1);
                if *byte > 0 {
                    break;
                }
            }
        }
        if self.range < 0x100 {
            self.range <<= 8;
            self.bytes.push((self.low >> 8) as u8);
            self.low = (self.low & 0xff) << 8;
        }
    }

    fn number(&mut self, value: i32, has_sign: bool) {
        self.bit(0, value == 0);
        if value == 0 {
            return;
        }
        let size = value.unsigned_abs();
        let length = size.ilog2() as usize;
        for at in 0..length {
            self.bit(1 + at.min(9), true);
        }
        self.bit(1 + length.min(9), false);
        for place in (0..length).rev() {
            self.bit(22 + place.min(9), size >> place & 1 == 1);
        }
        if has_sign {
            self.bit(11 + length.min(10), value < 0);
        }
    }

    /// Ends with random data.
    fn finish(mut self, random: &mut Random, count: usize) -> (Vec<u8>, States) {
        // Without a carry into the bytes before.
        let end = self.low + random.below(self.range.min(0x10000 - self.low));
        self.bytes.extend([(end >> 8) as u8, end as u8]);
        let more = (0..count).map(|_| random.below(256) as u8);
        self.bytes.extend(more);
        (self.bytes, self.states)
    }
}

/// What the next header changes.
#[derive(Clone)]
struct State {
    states: States,
    /// The kind of wavelets, the quantiser, the scale of vectors, the rounding and the depth.
    values: [i32; 5],
    levels: u32,
    always_resets: bool,
    /// How many shifts chroma has, or nothing for gray.
    chroma: Option<u32>,
    most_levels: u32,
    most_references: u32,
}

fn write_quants(random: &mut Random, writer: &mut Writer, state: &State) {
    for _ in 0..if state.chroma.is_some() { 2 } else { 1 } {
        for level in 0..state.levels {
            // The third one of a level is the same as the second.
            for _ in 0..if level == 0 { 3 } else { 2 } {
                writer.number(random.signed(20), true);
            }
        }
    }
}

/// Writes a header and `count` random bytes.
fn write_packet(random: &mut Random, state: &mut State, is_key: bool, count: usize) -> Vec<u8> {
    let mut writer = Writer::new(state.states);
    writer.code(EVEN, is_key);
    if is_key || state.always_resets {
        writer.states = [EVEN; 32];
        state.values = [0; 5];
    }
    if is_key {
        state.levels = 1 + random.below(state.most_levels);
        state.always_resets = random.one_in(3);
        writer.number(0, false);
        writer.bit(0, state.always_resets);
        writer.number(0, false);
        writer.number(0, false);
        writer.number(state.levels as i32, false);
        writer.number(state.chroma.is_none().into(), false);
        if let Some(shift) = state.chroma {
            writer.number(shift as i32, false);
            writer.number(shift as i32, false);
        }
        writer.bit(0, false);
        writer.number(state.most_references as i32 - 1, false);
        write_quants(random, &mut writer, state);
    } else {
        let has_filters = random.one_in(2);
        writer.bit(0, has_filters);
        for _ in 0..if state.chroma.is_some() { 2 } else { 1 } {
            if !has_filters {
                break;
            }
            let is_diagonal = random.one_in(2);
            writer.bit(0, is_diagonal);
            if random.one_in(2) {
                writer.number(2, false);
                [0, 2, 10]
                    .iter()
                    .for_each(|&weight| writer.number(weight, false));
                continue;
            }
            let count = random.below(3);
            writer.number(count as i32, false);
            for _ in 0..=count {
                writer.number(random.below(20) as i32, false);
            }
        }
        let has_levels = random.one_in(3);
        writer.bit(0, has_levels);
        if has_levels {
            state.levels = 1 + random.below(state.most_levels);
            writer.number(state.levels as i32, false);
            write_quants(random, &mut writer, state);
        }
    }
    let quant = match random.one_in(5) {
        true => -128,
        false => random.below(260) as i32,
    };
    let scale = [1, 2, 4, 4, 8, 3][random.below(6) as usize];
    let new = [
        random.below(2) as i32,
        quant,
        scale,
        random.signed(20),
        random.below(2) as i32,
    ];
    for (new, old) in new.iter().zip(state.values) {
        writer.number(new - old, true);
    }
    state.values = new;
    let (data, states) = writer.finish(random, count);
    state.states = states;
    data
}

fn write(seed: u64) -> ((usize, usize), Vec<Vec<u8>>) {
    let random = &mut Random::new(seed);
    let chroma = [None, Some(0), Some(1), Some(1), Some(2)][random.below(5) as usize];
    let least = 2 << chroma.unwrap_or(0);
    let side = |random: &mut Random| (least + random.below(60)) as usize;
    let size = (side(random), side(random));
    let smallest = size.0.min(size.1) >> chroma.unwrap_or(0);
    let mut state = State {
        states: [EVEN; 32],
        values: [0; 5],
        levels: 1,
        always_resets: false,
        chroma,
        most_levels: smallest.ilog2().min(8),
        most_references: 1 + random.below(3),
    };
    let mut packets: Vec<Vec<u8>> = Vec::new();
    for number in 0..5 {
        let is_good = |packets: &[Vec<u8>]| {
            let mut decoder = Decoder::new(Codec::Snow);
            decoder.set_size(size.0, size.1);
            packets
                .iter()
                .all(|data| decoder.decode(data, None).is_ok())
        };
        for attempt in 0..30 {
            let mut next = state.clone();
            let is_key = number == 0 || attempt > 20 || random.one_in(5);
            packets.push(write_packet(
                random,
                &mut next,
                is_key,
                500 + size.0 * size.1 / 2,
            ));
            if is_good(&packets) {
                state = next;
                break;
            }
            packets.pop();
        }
    }
    (size, packets)
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_snow_matches_ffmpeg() {
    let write = |seed| {
        let (size, packets) = write(seed);
        avi(*b"SNOW", size, &[], &packets)
    };
    let decode = |file: &[u8]| decode_avi(Codec::Snow, file);
    compare("snow.avi", &["-cpuflags", "0"], write, decode);
}

/// FFmpeg encodes moving pictures with random options.
#[test]
#[ignore = "needs FFmpeg"]
fn encoded_snow_matches_ffmpeg() {
    for_each_seed("encoded.snow.avi", |seed, path| {
        let random = &mut Random::new(seed);
        let mut pick = |from: &[&str]| from[random.below(from.len() as u32) as usize].to_string();
        let size = pick(&["64x48", "96x80", "75x61", "128x96"]);
        let input = format!("testsrc2=size={size},rotate=t*{seed}");
        // Only the short wavelets can keep every sample.
        let (kind, quant) = match pick(&["0", "1"]).as_str() {
            "0" => ("0", pick(&["1", "3", "8"])),
            _ => ("1", pick(&["0.001", "1", "3", "8"])),
        };
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &input])
            .args(["-frames:v", "6", "-c:v", "snow", "-strict", "-2"])
            .args([
                "-pix_fmt",
                &pick(&["yuv420p", "yuv444p", "yuv410p", "gray"]),
            ])
            .args([
                "-pred",
                kind,
                "-qscale",
                &quant,
                "-refs",
                &pick(&["1", "2", "5"]),
            ])
            .args(["-flags", &pick(&["+qpel", "+qpel+mv4", "+mv4"])])
            .args(["-g", &pick(&["4", "20"]), "-threads", "1"])
            .arg(path)
            .status();
        assert!(status.expect("FFmpeg should be installed").success());
        let frames = decode_avi(Codec::Snow, &fs::read(path).unwrap());
        assert!(frames.iter().all(|frame| !frame.is_damaged()));
        (frames, ffmpeg(path, &["-cpuflags", "0"]))
    });
}
