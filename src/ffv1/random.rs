//! Lets FFmpeg encode random pictures, which have to come back as they were.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use super::header::checksum;
use crate::random::{Random, decode_avi, for_each_seed};
use crate::{Codec, Decoder, FieldOrder};

/// What FFmpeg calls a kind of samples, the number of bits, and the planes with their
/// shifts.
type Kind = (&'static str, u32, &'static [(usize, usize)]);

const ONE: (usize, usize) = (0, 0);

const KINDS: &[Kind] = &[
    ("yuv420p", 8, &[ONE, (1, 1), (1, 1)]),
    ("yuv422p", 8, &[ONE, (1, 0), (1, 0)]),
    ("yuv444p", 8, &[ONE; 3]),
    ("yuv440p", 8, &[ONE, (0, 1), (0, 1)]),
    ("yuv411p", 8, &[ONE, (2, 0), (2, 0)]),
    ("yuv410p", 8, &[ONE, (2, 2), (2, 2)]),
    ("yuva420p", 8, &[ONE, (1, 1), (1, 1), ONE]),
    ("yuva444p", 8, &[ONE; 4]),
    ("gray", 8, &[ONE]),
    ("ya8", 8, &[ONE; 2]),
    ("bgr0", 8, &[ONE; 3]),
    ("bgra", 8, &[ONE; 4]),
    ("yuv420p9le", 9, &[ONE, (1, 1), (1, 1)]),
    ("yuv420p10le", 10, &[ONE, (1, 1), (1, 1)]),
    ("yuv422p10le", 10, &[ONE, (1, 0), (1, 0)]),
    ("yuva422p10le", 10, &[ONE, (1, 0), (1, 0), ONE]),
    ("yuv444p12le", 12, &[ONE; 3]),
    ("yuv422p14le", 14, &[ONE, (1, 0), (1, 0)]),
    ("yuv420p16le", 16, &[ONE, (1, 1), (1, 1)]),
    ("yuva444p16le", 16, &[ONE; 4]),
    ("gray10le", 10, &[ONE]),
    ("gray16le", 16, &[ONE]),
    ("gbrp9le", 9, &[ONE; 3]),
    ("gbrp10le", 10, &[ONE; 3]),
    ("gbrap10le", 10, &[ONE; 4]),
    ("gbrp12le", 12, &[ONE; 3]),
    ("gbrap12le", 12, &[ONE; 4]),
    ("gbrp14le", 14, &[ONE; 3]),
    ("gbrp16le", 16, &[ONE; 3]),
    ("gbrap16le", 16, &[ONE; 4]),
];

/// Makes a plane of areas with one value, slopes and noise.
fn plane(random: &mut Random, (width, height): (usize, usize), bits: u32) -> Vec<u16> {
    let mut samples = vec![random.below(1 << bits) as u16; width * height];
    for _ in 0..random.below(6) {
        let (left, top) = (random.below(width as u32), random.below(height as u32));
        let start = random.below(1 << bits);
        let slopes = [random.below(3), random.below(3)];
        let noise = 1 << random.below(bits + 1);
        for y in top as usize..height {
            for x in left as usize..width {
                let slope = slopes[0] * x as u32 + slopes[1] * y as u32;
                let value = start + slope + random.below(noise);
                samples[y * width + x] = (value & ((1 << bits) - 1)) as u16;
            }
        }
    }
    samples
}

fn encode(input: &[&str], options: &[String], samples: &[u8], path: &Path) {
    let mut ffmpeg = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "rawvideo"])
        .args(input)
        .args(["-i", "-", "-c:v", "ffv1", "-threads", "1"])
        .args(options)
        .args(["-f", "avi"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("FFmpeg should be installed");
    ffmpeg.stdin.take().unwrap().write_all(samples).unwrap();
    assert!(ffmpeg.wait().unwrap().success(), "{input:?} {options:?}");
}

/// Whether FFmpeg can make this many slices. There are sizes where the last samples of Cb
/// or Cr would be in none of them. It checks this too, but not well enough for 4:1:1 and
/// 4:1:0. It also writes wrong places for slices with hardly any samples.
fn can_split(size: (usize, usize), shifts: (usize, usize), count: usize) -> bool {
    let is_fine = |size: usize, shift: usize, count: usize| {
        let start = size * (count - 1) / count;
        let end = (start >> shift) + (size - start).div_ceil(1 << shift);
        let has_places = (0..count).all(|number| {
            let start = size * number / count;
            let length = size * (number + 1) / count - start;
            (start + 1) * count / size == number && (length + 1) * count / size == 1
        });
        count < size >> shift && end >= size.div_ceil(1 << shift) && has_places
    };
    (1..=count).any(|rows| {
        let columns = count / rows;
        rows * columns == count
            && (rows..=2 * rows).contains(&columns)
            && is_fine(size.0, shifts.0, columns)
            && is_fine(size.1, shifts.1, rows)
    })
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_ffv1_matches_ffmpeg() {
    compare("ffv1.avi", 3);
}

/// FFmpeg can still write this version if it is asked to experiment.
#[test]
#[ignore = "needs FFmpeg"]
fn random_ffv1_version_2_matches_ffmpeg() {
    compare("v2.ffv1.avi", 2);
}

/// Compares videos that have this version, or an older one at times if it is 3.
fn compare(extension: &str, newest: u32) {
    for_each_seed(extension, |seed, path| {
        let mut random = Random::new(seed);
        let (name, bits, shifts) = KINDS[random.below(KINDS.len() as u32) as usize];
        // FFmpeg gets the places of slices wrong if they are as wide or as high as a sample.
        let size = (
            2 + random.below(160) as usize,
            2 + random.below(160) as usize,
        );
        let count = 1 + random.below(5) as usize;
        // In the order in which FFmpeg takes them, and in ours.
        let (mut samples, mut expected) = (Vec::new(), Vec::new());
        let is_packed = matches!(name, "ya8" | "bgr0" | "bgra");
        let mut planes: Vec<Vec<u16>> = Vec::new();
        for _ in 0..count {
            // At times two frames are the same.
            if planes.is_empty() || !random.one_in(5) {
                let size =
                    |&(x, y): &(usize, usize)| (size.0.div_ceil(1 << x), size.1.div_ceil(1 << y));
                let planes_now = shifts
                    .iter()
                    .map(|shifts| plane(&mut random, size(shifts), bits));
                planes = planes_now.collect();
            }
            for &sample in planes.iter().flatten() {
                expected.extend(&sample.to_le_bytes()[..if bits > 8 { 2 } else { 1 }]);
            }
            if !is_packed {
                samples = expected.clone();
                continue;
            }
            for i in 0..planes[0].len() {
                // Ours are green, blue and red.
                let order: &[usize] = if name == "ya8" {
                    &[0, 1]
                } else {
                    &[1, 0, 2, 3]
                };
                let pixel = order
                    .iter()
                    .map(|&plane| planes.get(plane).map_or(0, |p| p[i] as u8));
                samples.extend(pixel);
            }
        }

        let is_golomb = bits == 8 && random.one_in(2);
        let level = if newest == 2 || bits > 8 || random.one_in(2) {
            newest
        } else {
            random.below(2)
        };
        let mut options = vec![
            ("-level", level.to_string()),
            ("-context", random.below(2).to_string()),
            ("-g", (1 + random.below(4)).to_string()),
        ];
        let coder = if is_golomb {
            "rice"
        } else {
            ["range_def", "range_tab"][random.below(2) as usize]
        };
        options.push(("-coder", coder.into()));
        let field = random.below(3) as usize;
        if level == 3 {
            options.push(("-slicecrc", random.below(2).to_string()));
            let filter = format!("setfield={},setsar=12/11", ["prog", "tff", "bff"][field]);
            options.push(("-vf", filter));
        }
        if level == 2 {
            options.push(("-strict", "experimental".into()));
        }
        if level >= 2 {
            let counts = [4, 6, 9, 12, 16, 24]
                .into_iter()
                .filter(|&count| can_split(size, *shifts.get(1).unwrap_or(&ONE), count));
            let counts: Vec<_> = [1].into_iter().chain(counts).collect();
            let count = counts[random.below(counts.len() as u32) as usize];
            options.push(("-slices", count.to_string()));
        }
        let options = options
            .into_iter()
            .flat_map(|(name, value)| [name.into(), value]);
        let mut options: Vec<String> = options.collect();
        let size_text = format!("{}x{}", size.0, size.1);
        let input = ["-pix_fmt", name, "-s", &size_text];
        if level >= 2 && !is_golomb && random.one_in(3) {
            // With two passes there are tables just for this video.
            let log = path.with_extension("log");
            let log = log.to_str().unwrap();
            options.extend(["-passlogfile", log, "-pass", "1"].map(String::from));
            encode(&input, &options, &samples, path);
            *options.last_mut().unwrap() = "2".into();
            encode(&input, &options, &samples, path);
            fs::remove_file(format!("{log}-0.log")).unwrap();
        } else {
            encode(&input, &options, &samples, path);
        }

        let frames = decode_avi(Codec::Ffv1, &fs::read(path).unwrap());
        for frame in &frames {
            assert!(!frame.is_damaged());
            if level == 3 {
                let orders = [
                    None,
                    Some(FieldOrder::TopFirst),
                    Some(FieldOrder::BottomFirst),
                ];
                assert_eq!(frame.interlaced(), orders[field]);
                assert_eq!(frame.pixel_aspect(), Some((12, 11)));
            }
        }
        (frames, expected)
    });
}

/// Headers have a checksum, so other tests with damaged data do not get beyond it.
#[test]
fn damaged_headers_do_not_panic() {
    damage_header(include_bytes!("../../tests/data/random-4.ffv1.avi"));
    damage_header(include_bytes!("../../tests/data/random-89.v2.ffv1.avi"));
}

fn damage_header(file: &[u8]) {
    let find = |name: &[u8]| {
        let at = file.windows(name.len()).position(|w| w == name).unwrap() + name.len() + 4;
        let size = u32::from_le_bytes(file[at - 4..at].try_into().unwrap());
        &file[at..at + size as usize]
    };
    let format = find(b"strf");
    let number = |at: usize| u32::from_le_bytes(format[at..at + 4].try_into().unwrap()) as usize;
    let config = &format[40..number(0)];
    let packet = find(b"movi00dc");
    let mut decoded = 0;
    for seed in 0..500 {
        let mut random = Random::new(seed);
        let mut config = config[..config.len() - 4].to_vec();
        for _ in 0..random.below(4) {
            let place = random.below(config.len() as u32) as usize;
            config[place] ^= 1 << random.below(8);
        }
        config.extend(checksum(&config).to_be_bytes());
        let mut decoder = Decoder::new(Codec::Ffv1);
        decoder.set_size(number(4), number(8));
        if decoder.configure(&config).is_ok() {
            decoded += u32::from(decoder.decode(packet, None).is_ok());
        }
    }
    // Some of them have no damage at all.
    assert!(decoded > 80, "{decoded}");
}
