//! Decodes damaged streams for as long as wanted. No input may cause a panic, an endless
//! loop or an overflow:
//!
//! `cargo test --profile fuzz --test fuzz -- --ignored`
//!
//! `VIDEO_TRACER_SEED` and `VIDEO_TRACER_ROUNDS` choose what is tried. A failure names the
//! stream and the seed.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, thread};

use common::{B_PICTURES_FIRST, STREAMS, Stream};

struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize % end.max(1)
    }
}

/// Changes, removes, repeats or adds some of the data.
fn damage(data: &mut Vec<u8>, random: &mut Random) {
    for _ in 0..=random.below(6) {
        // Half of the time near the start, where the headers are.
        let end = [data.len(), data.len().min(80)][random.below(2)];
        let at = random.below(end);
        match random.below(7) {
            0..=2 if !data.is_empty() => data[at] ^= 1 << random.below(8),
            3 if !data.is_empty() => data[at] = random.below(256) as u8,
            4 => {
                let end = data.len().min(at + random.below(20));
                data.drain(at..end);
            }
            5 => {
                let part = data[at..data.len().min(at + 40)].to_vec();
                let to = random.below(data.len() + 1);
                data.splice(to..to, part);
            }
            _ => {
                let bytes: Vec<u8> = (0..6).map(|_| random.below(256) as u8).collect();
                data.splice(at..at, bytes);
            }
        }
    }
}

/// Widths and heights to try in place of the right ones.
const SIZES: [usize; 9] = [0, 1, 15, 16, 17, 100, 0xffff, 0x7fff_ffff, 0xffff_ffff];

fn round(stream: &Stream, seed: u64) {
    let mut random = Random(seed.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut decoder = stream.decoder(1 + random.below(2));
    let mut packets: Vec<Vec<u8>> = match random.below(2) {
        // The start codes can be damaged too.
        0 => {
            let mut data = stream.data.to_vec();
            damage(&mut data, &mut random);
            stream.split(&data).into_iter().map(Vec::from).collect()
        }
        _ => stream.packets().into_iter().map(Vec::from).collect(),
    };
    for packet in &mut packets {
        if random.below(3) == 0 {
            damage(packet, &mut random);
        }
    }
    if random.below(8) == 0 {
        let mut config = stream.config().to_vec();
        damage(&mut config, &mut random);
        let _ = decoder.configure(&config);
    }
    // The size in a damaged container can be anything.
    let wrong_size = (random.below(8) == 0).then(|| random.below(packets.len()));
    for (index, packet) in packets.iter().enumerate() {
        if wrong_size == Some(index) {
            let mut side = || SIZES[random.below(SIZES.len())];
            decoder.set_size(side(), side());
        }
        match random.below(20) {
            0 => decoder.set_key_frame(random.below(2) == 0),
            _ => stream.tell_key_frame(index, &mut decoder),
        }
        let _ = decoder.decode(packet, None);
        while decoder.next_frame().is_some() {}
        if random.below(40) == 0 {
            decoder.reset();
        }
    }
    decoder.flush();
    while decoder.next_frame().is_some() {}
}

#[test]
#[ignore = "takes long"]
fn damaged_streams() {
    let number = |name: &str, default: u64| {
        env::var(name).map_or(default, |value| value.parse().expect("a number"))
    };
    let first = number("VIDEO_TRACER_SEED", 0);
    let rounds = number("VIDEO_TRACER_ROUNDS", 300);
    let next = AtomicUsize::new(0);
    let failures = AtomicUsize::new(0);
    let streams: Vec<&Stream> = STREAMS.iter().chain(B_PICTURES_FIRST).collect();
    let work = || {
        while let Some(&stream) = streams.get(next.fetch_add(1, Ordering::Relaxed)) {
            for seed in first..first + rounds {
                if catch_unwind(AssertUnwindSafe(|| round(stream, seed))).is_err() {
                    eprintln!("{} fails with seed {seed}", stream.name);
                    failures.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    };
    let threads = thread::available_parallelism().map_or(1, |count| count.get());
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(work);
        }
    });
    assert_eq!(failures.into_inner(), 0);
}
