//! Writes IFF pictures and animations with random contents.

use super::random::{Video, compare};
use crate::Codec;
use crate::old::bytes;
use crate::old::titles::random::{any_size, below};
use crate::random::Random;

fn word(number: usize) -> [u8; 2] {
    (number as u16).to_be_bytes()
}

fn long(number: usize) -> [u8; 4] {
    (number as u32).to_be_bytes()
}

fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let gap = &[0][..data.len() % 2];
    [name, &long(data.len())[..], data, gap].concat()
}

/// The chunk with the size and what the pixels are.
fn header(size: (usize, usize), bits: usize, mask: u8, compression: u8) -> Vec<u8> {
    let data = [
        &[word(size.0), word(size.1), [0; 2], [0; 2]].concat()[..],
        &[bits as u8, mask, compression, 0, 0, 1, 1, 1],
        &word(size.0),
        &word(size.1),
    ];
    chunk(b"BMHD", &data.concat())
}

/// Packs bytes as runs and single ones.
fn pack(random: &mut Random, data: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let left = &data[at..];
        let same = left.iter().take(128).take_while(|&&byte| byte == left[0]);
        let same = same.count();
        if same > 1 && !random.one_in(5) {
            packed.extend([(257 - same) as u8, left[0]]);
            at += same;
        } else {
            let count = 1 + below(random, left.len().min(128));
            packed.push((count - 1) as u8);
            packed.extend(&left[..count]);
            at += count;
        }
        if random.one_in(30) {
            packed.push(0x80);
        }
    }
    packed
}

/// Some bytes with runs in them.
fn contents(random: &mut Random, size: usize) -> Vec<u8> {
    let mut data = Vec::new();
    while data.len() < size {
        let count = 1 + below(random, size - data.len());
        match random.one_in(2) {
            true => data.extend(bytes(random, count)),
            false => data.extend(vec![random.below(256) as u8; count]),
        }
    }
    data
}

/// What the pixels are, in a mode of the Amiga.
struct Mode {
    bits: usize,
    mask: u8,
    flags: usize,
    colors: usize,
}

impl Mode {
    fn any(random: &mut Random) -> Mode {
        let bits = 1 + random.below(8) as usize;
        let is_held = bits > 4 && random.one_in(2);
        let is_half_bright = bits == 6 && !is_held && random.one_in(2);
        Mode {
            bits,
            mask: match is_held || bits < 8 {
                true => random.below(3) as u8,
                false => 0,
            },
            flags: usize::from(is_held) << 11 | usize::from(is_half_bright) << 7,
            colors: match (is_held, is_half_bright) {
                (true, _) if bits > 6 => 64,
                (true, _) => 16,
                (_, true) => 32,
                _ => 1 << bits,
            },
        }
    }

    fn pixels(&self) -> &'static str {
        match self.flags {
            0x800 => "rgb0",
            _ => "pal8",
        }
    }

    fn chunks(&self, random: &mut Random) -> Vec<u8> {
        let colors = chunk(b"CMAP", &bytes(random, 3 * self.colors));
        [colors, chunk(b"CAMG", &long(self.flags))].concat()
    }
}

fn form(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    chunk(b"FORM", &[name, data].concat())
}

/// One picture.
fn still(size: (usize, usize), pixels: &'static str, name: &[u8; 4], data: Vec<u8>) -> Video {
    Video {
        size,
        pixels,
        config: Vec::new(),
        packets: vec![[name, &data[..]].concat()],
        file: Some(form(name, &data)),
    }
}

#[test]
#[ignore = "needs FFmpeg"]
fn random_iff_matches_ffmpeg() {
    compare(Codec::AmigaIff, "iff", |random| match random.below(3) {
        0 => planes(random),
        1 => other_picture(random),
        _ => animation(random),
    });
}

/// ILBM and ACBM.
fn planes(random: &mut Random) -> Video {
    let size = any_size(random, 1, 90);
    let row = size.0.div_ceil(16) * 2;
    let mut mode = Mode::any(random);
    let is_contiguous = random.one_in(4);
    let is_deep = !is_contiguous && random.one_in(4);
    if is_deep {
        mode = Mode {
            bits: [24, 32][random.below(2) as usize],
            mask: 0,
            flags: 0,
            colors: 0,
        };
    }
    let count = mode.bits + usize::from(mode.mask == 1);
    let compression = match (is_contiguous, mode.flags == 0x800 || is_deep) {
        (true, _) => 0,
        (_, true) => random.below(2) as u8,
        _ => random.below(3) as u8,
    };
    let mut body = Vec::new();
    match compression {
        0 => body = bytes(random, row * count * size.1),
        1 => {
            for _ in 0..count * size.1 {
                let data = contents(random, row);
                body.extend(pack(random, &data));
            }
        }
        _ => {
            for _ in 0..count {
                body.extend(columns(random, row / 2 * size.1));
            }
        }
    }
    let mut pixels = mode.pixels();
    let mut data = header(size, mode.bits, mode.mask, compression);
    if is_deep {
        pixels = "rgb0";
    } else if random.one_in(6) && (mode.bits < 8 || compression < 2) {
        // Without colors, there are shades of gray.
        if mode.bits == 8 && mode.flags == 0 {
            pixels = "gray";
        }
        data.extend(chunk(b"CAMG", &long(mode.flags & 0x800)));
    } else {
        data.extend(mode.chunks(random));
    }
    let name = if is_contiguous { b"ACBM" } else { b"ILBM" };
    let place = if is_contiguous { b"ABIT" } else { b"BODY" };
    data.extend(chunk(place, &body));
    still(size, pixels, name, data)
}

/// One plane as on the Atari ST: commands, and then words.
fn columns(random: &mut Random, size: usize) -> Vec<u8> {
    let (mut commands, mut data) = (Vec::new(), Vec::new());
    let mut left = size;
    while left > 0 {
        let count = 1 + below(random, left);
        let is_run = random.one_in(2);
        let is_long = count > 127 || is_run && count == 1 || random.one_in(5);
        if is_long {
            commands.push(is_run.into());
            data.extend(word(count));
        } else {
            commands.push(if is_run { count } else { 256 - count } as u8);
        }
        data.extend(bytes(random, if is_run { 2 } else { 2 * count }));
        left -= count;
    }
    let size = 2 + commands.len() + data.len();
    let count = word(commands.len() + 2);
    [&b"VDAT"[..], &long(size), &count, &commands, &data].concat()
}

/// PBM, RGB8, RGBN and DEEP.
fn other_picture(random: &mut Random) -> Video {
    let size = any_size(random, 1, 90);
    let all = size.0 * size.1;
    match random.below(4) {
        0 => {
            let mode = Mode {
                mask: 0,
                ..Mode::any(random)
            };
            let compression = random.below(2) as u8;
            let mut body = Vec::new();
            for _ in 0..size.1 {
                let mut row = contents(random, size.0);
                row.iter_mut().for_each(|pixel| *pixel >>= 8 - mode.bits);
                if compression == 1 {
                    row = pack(random, &row);
                } else if !size.0.is_multiple_of(2) {
                    row.push(0);
                }
                body.extend(row);
            }
            let data = [
                header(size, mode.bits, 0, compression),
                mode.chunks(random),
                chunk(b"BODY", &body),
            ];
            still(size, mode.pixels(), b"PBM ", data.concat())
        }
        1 => {
            let is_large = random.one_in(2);
            let (name, bits, most) = match is_large {
                true => (b"RGB8", 25, 127),
                false => (b"RGBN", 13, 7),
            };
            let mut body = Vec::new();
            let mut left = all;
            while left > 0 {
                let count = 1 + below(random, left);
                let short = if count > most { 0 } else { count as u8 };
                body.extend(bytes(random, if is_large { 3 } else { 1 }));
                // The bit above has another use.
                let rest = random.below(256) as u8;
                body.push(rest & !(most as u8) | short);
                if short == 0 {
                    body.push(if count > 255 { 0 } else { count as u8 });
                    if count > 255 {
                        body.extend(word(count));
                    }
                }
                left -= count;
            }
            // FFmpeg stops before the last few bytes.
            body.extend([0; 4]);
            let data = [header(size, bits, 0, 4), chunk(b"BODY", &body)].concat();
            still(size, if is_large { "bgr0" } else { "rgb444" }, name, data)
        }
        _ => deep(random, size),
    }
}

fn deep(random: &mut Random, size: (usize, usize)) -> Video {
    let orders = [
        (&[1, 2, 3][..], "rgb24"),
        (&[1, 2, 3, 4], "rgb0"),
        (&[3, 2, 1, 4], "bgr0"),
    ];
    let (order, pixels) = orders[random.below(3) as usize];
    let count = order.len();
    let compression = match count {
        3 => 0,
        _ => [0, 1, 5][random.below(3) as usize],
    };
    let steps = (0..16).flat_map(|_| {
        let step = random.below(4) * random.below(256);
        (step as u8 as i8 as i16).to_be_bytes()
    });
    let steps = steps.collect::<Vec<u8>>();
    let mut body = Vec::new();
    for _ in 0..size.1 {
        match compression {
            0 => body.extend(bytes(random, count * size.0)),
            1 => {
                // FFmpeg loses a pixel if new ones go on in the next row.
                let mut left = size.0;
                while left > 0 {
                    let number = 1 + below(random, left.min(128));
                    if number > 1 && random.one_in(2) {
                        body.push((257 - number) as u8);
                        body.extend(bytes(random, 4));
                    } else {
                        body.push(number as u8 - 1);
                        body.extend(bytes(random, 4 * number));
                    }
                    left -= number;
                }
            }
            _ => {
                for _ in 0..4 {
                    let mut numbers = Vec::new();
                    let mut x = 0;
                    while x < size.0 {
                        let number = random.below(16) as usize;
                        numbers.push(number as u8);
                        x += 1;
                        if steps[2 * number + 1] == 0 && steps[2 * number] == 0 {
                            let count = random.below(16) as usize;
                            numbers.push(count as u8);
                            x += count;
                        }
                    }
                    numbers.push(0);
                    let pairs = numbers.as_chunks().0.iter();
                    body.extend(pairs.map(|[high, low]| high << 4 | low));
                }
            }
        }
    }
    let kinds = order.iter().flat_map(|&kind| [0, kind, 0, 8]);
    let order = [long(count).to_vec(), kinds.collect()].concat();
    let size_data = [word(size.0), word(size.1), word(compression), [1, 1]];
    let data = [
        chunk(b"DGBL", &size_data.concat()),
        chunk(b"DPEL", &order),
        chunk(b"TVDC", &steps),
        chunk(b"DBOD", &body),
    ];
    still(size, pixels, b"DEEP", data.concat())
}

/// What a difference is written for.
struct Shape {
    width: usize,
    height: usize,
    /// The bytes of a plane in one row.
    row: usize,
    count: usize,
}

fn animation(random: &mut Random) -> Video {
    let size = match random.one_in(10) {
        true => (300 + random.below(40) as usize, 20),
        // FFmpeg has too little memory for very narrow ones.
        false => (16 + random.below(75) as usize, any_size(random, 1, 90).1),
    };
    let mut mode = Mode::any(random);
    let count = mode.bits + usize::from(mode.mask == 1);
    if count > 8 {
        mode.mask = 0;
    }
    let shape = Shape {
        width: size.0,
        height: size.1,
        row: size.0.div_ceil(16) * 2,
        count: count.min(8),
    };
    let compression = random.below(2) as u8;
    let start = {
        let mut body = Vec::new();
        for _ in 0..shape.count * size.1 {
            let data = contents(random, shape.row);
            body.extend(match compression {
                0 => data,
                _ => pack(random, &data),
            });
        }
        let parts = [
            header(size, mode.bits, mode.mask, compression),
            mode.chunks(random),
            chunk(b"BODY", &body),
        ];
        parts.concat()
    };
    let kinds = [
        (3, 0),
        (5, 0),
        (5, 2),
        (7, 0),
        (7, 1),
        (8, 0),
        (8, 1),
        (b'J', 0),
        (b'd', 0),
        (b'e', 0),
        (b'l', 0),
        (b'l', 1),
    ];
    let (kind, flags) = kinds[random.below(12) as usize];
    let mut pictures = vec![start];
    for _ in 0..random.below(6) {
        let difference = difference(random, &shape, kind, flags == 1);
        let mut info = vec![kind];
        info.extend([0; 11]);
        info.extend([0, 0, 0, 1, 0, 0]);
        info.resize(20, 0);
        info.extend(long(flags));
        info.resize(40, 0);
        let mut picture = chunk(b"ANHD", &info);
        // FFmpeg does not change the colors that come from these.
        if mode.flags & 0x80 == 0 && mode.mask != 1 && random.one_in(4) {
            picture.extend(chunk(b"CMAP", &bytes(random, 3 * mode.colors)));
        }
        picture.extend(chunk(b"DLTA", &difference));
        pictures.push(picture);
    }
    let forms: Vec<u8> = pictures
        .iter()
        .flat_map(|data| form(b"ILBM", data))
        .collect();
    Video {
        size,
        pixels: mode.pixels(),
        config: Vec::new(),
        packets: pictures
            .iter()
            .map(|data| [b"ILBM", &data[..]].concat())
            .collect(),
        file: Some(form(b"ANIM", &forms)),
    }
}

fn difference(random: &mut Random, shape: &Shape, kind: u8, is_long: bool) -> Vec<u8> {
    if kind == b'J' {
        return groups(random, shape);
    }
    // All planes start with their places, and some kinds have a second part.
    let mut places = [[0; 4]; 16];
    let mut all = vec![0; 64];
    for plane in 0..shape.count {
        if random.one_in(5) {
            continue;
        }
        let (first, second) = match kind {
            3 => (row_words(random, shape), Vec::new()),
            5 => column_commands(random, shape, 1, 1),
            7 => column_commands(random, shape, if is_long { 4 } else { 2 }, 1),
            8 if is_long => column_commands(random, shape, 4, 4),
            8 => column_commands(random, shape, 2, 2),
            b'd' => (list(random, shape, plane, 4), Vec::new()),
            b'e' => (list(random, shape, plane, 2), Vec::new()),
            _ => word_list(random, shape, plane, !is_long),
        };
        let unit = if kind == b'l' { 2 } else { 1 };
        places[plane] = long(all.len() / unit);
        all.extend(first);
        all.resize(all.len().next_multiple_of(2), 0);
        if matches!(kind, 7 | b'l') {
            places[plane + 8] = long(all.len() / unit);
            all.extend(second);
            all.resize(all.len().next_multiple_of(2), 0);
        }
    }
    all[..64].copy_from_slice(places.as_flattened());
    // FFmpeg does not read the last commands if they are in the last few bytes.
    all.extend([0; 8]);
    all
}

fn row_words(random: &mut Random, shape: &Shape) -> Vec<u8> {
    let mut data = Vec::new();
    let mut at = 0;
    let all = shape.row * shape.height / 2;
    loop {
        if random.one_in(3) {
            // A few words. The first one is a step behind the last place.
            let skip = below(random, 20);
            let first = at + skip + 1;
            if first >= all {
                break;
            }
            let count = 1 + below(random, all - first);
            data.extend(word(65536 - 2 - skip));
            data.extend(word(count));
            data.extend(bytes(random, 2 * count));
            at = first + count - 1;
        } else {
            let skip = below(random, 20);
            if at + skip >= all {
                break;
            }
            data.extend(word(skip));
            data.extend(bytes(random, 2));
            at += skip;
        }
    }
    data.extend([0xff; 2]);
    data
}

/// Commands for columns. Kind 7 has the data apart from them.
fn column_commands(
    random: &mut Random,
    shape: &Shape,
    wide: usize,
    size: usize,
) -> (Vec<u8>, Vec<u8>) {
    let has_second = wide > size;
    let (mut commands, mut data) = (Vec::new(), Vec::new());
    for left in (0..shape.row).step_by(wide) {
        let narrow = wide.min(shape.row - left);
        let number = |size: usize, number: usize| long(number)[4 - size..].to_vec();
        let top = match (size, narrow) {
            (1, _) => 0x80,
            (4, 4) => 1 << 31,
            _ => 0x8000,
        };
        let mut column = Vec::new();
        let mut count = 0;
        let mut y = 0;
        while y < shape.height && !random.one_in(6) {
            let rows = 1 + below(random, (shape.height - y).min(127));
            count += 1;
            y += rows;
            let kind = random.below(3);
            let new = match kind {
                0 => {
                    column.extend(number(size, rows));
                    continue;
                }
                1 => {
                    column.extend(number(size, 0));
                    column.extend(number(size.min(narrow), rows));
                    1
                }
                _ => {
                    column.extend(number(size, top | rows));
                    rows
                }
            };
            for _ in 0..new {
                let place = if has_second { &mut data } else { &mut column };
                place.extend(bytes(random, narrow));
                if has_second {
                    place.extend(vec![0; wide - narrow]);
                }
            }
        }
        commands.extend(number(size, count));
        commands.extend(column);
    }
    (commands, data)
}

/// Where something is that is `rows` high, for a plane of its own. This counts bytes.
fn any_place(
    random: &mut Random,
    shape: &Shape,
    plane: usize,
    wide: usize,
) -> Option<(usize, usize)> {
    let short = shape.width.div_ceil(8);
    let x = random.below(short as u32) as usize;
    let y = random.below(shape.height as u32) as usize;
    let rows = 1 + below(random, shape.height - y);
    let pitch = shape.row * shape.count;
    let end = (y + rows - 1) * pitch + plane * shape.row + x + wide;
    (end <= pitch * shape.height).then_some((y * short + x, rows))
}

fn list(random: &mut Random, shape: &Shape, plane: usize, size: usize) -> Vec<u8> {
    let mut data = Vec::new();
    let mut count = 0;
    let number = |number: usize| long(number)[4 - size..].to_vec();
    for _ in 0..random.below(20) {
        let Some((place, rows)) = any_place(random, shape, plane, size) else {
            continue;
        };
        let is_run = random.one_in(2);
        data.extend(number(if is_run { rows } else { rows.wrapping_neg() }));
        data.extend(long(place));
        data.extend(bytes(random, if is_run { size } else { size * rows }));
        count += 1;
    }
    [number(count), data].concat()
}

fn word_list(
    random: &mut Random,
    shape: &Shape,
    plane: usize,
    is_down: bool,
) -> (Vec<u8>, Vec<u8>) {
    let (mut data, mut places) = (Vec::new(), Vec::new());
    for _ in 0..random.below(20) {
        let Some((place, rows)) = any_place(random, shape, plane, 2) else {
            continue;
        };
        if place % 2 != 0 {
            continue;
        }
        let count = match is_down {
            true => rows,
            false => 1 + random.below(2) as usize * usize::from(rows > 1),
        };
        let is_run = random.one_in(2);
        places.extend(word(place / 2));
        places.extend(word(if is_run { count.wrapping_neg() } else { count }));
        data.extend(bytes(random, if is_run { 2 } else { 2 * count }));
    }
    places.extend([0xff; 2]);
    (data, places)
}

fn groups(random: &mut Random, shape: &Shape) -> Vec<u8> {
    let short = shape.width.div_ceil(8);
    let (screen, left) = match 40usize.saturating_sub(short) / 2 {
        0 => (short, 0),
        left => (40, left),
    };
    let mut data = Vec::new();
    for _ in 0..random.below(8) {
        let is_wide = random.one_in(2);
        let rows = 1 + below(random, shape.height);
        let wide = if is_wide { 1 + below(random, short) } else { 1 };
        data.extend(word(1 + usize::from(is_wide)));
        data.extend(word(random.below(2) as usize));
        data.extend(word(rows));
        if is_wide {
            data.extend(word(wide));
        }
        let count = random.below(4) as usize;
        data.extend(word(count));
        for _ in 0..count {
            let x = random.below((short - wide + 1) as u32) as usize;
            let y = random.below((shape.height - rows + 1) as u32) as usize;
            data.extend(word(y * screen + left + x));
            data.extend(bytes(random, rows * shape.count * wide));
            data.resize(data.len().next_multiple_of(2), 0);
        }
    }
    data.extend([0; 2]);
    data
}
