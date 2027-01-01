//! Where the samples are in each layout, and the names of the layouts.

use crate::picture::ChromaFormat::{self, Gray, Yuv410, Yuv411, Yuv420, Yuv422, Yuv440, Yuv444};

/// How values are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Values {
    Bytes,
    /// Two bytes for each value. The lowest `drop` bits mean nothing, and `bits` are left.
    Words {
        is_big: bool,
        drop: u32,
        bits: u8,
    },
    /// Three values with 10 bits in each four bytes, from the highest bits or from the lowest
    /// ones on. `skip` bits come before the first one.
    Tens {
        is_big: bool,
        from_top: bool,
        skip: u32,
    },
    /// The highest 8 bits of 32 values, and then the lowest two of each.
    HighAndLow,
    /// The highest 8 bits of all values in a row, and then the other bits of each.
    HighRow(u8),
    /// Values with 10 bits and no gaps, even between rows.
    TensWithoutGaps,
    /// Red, green and blue in a few bits each, as masks for a number with some bytes.
    Masks {
        is_big: bool,
        bytes: usize,
        masks: [u32; 3],
    },
}

impl Values {
    /// How many bits a sample has in the picture.
    pub fn bits(self) -> u8 {
        match self {
            Values::Bytes => 8,
            Values::Words { bits, .. } | Values::HighRow(bits) => bits,
            Values::Tens { .. } | Values::HighAndLow | Values::TensWithoutGaps => 10,
            Values::Masks { .. } => 8,
        }
    }

    /// How many bytes this many values need.
    pub fn bytes(self, count: usize) -> usize {
        match self {
            Values::Bytes => count,
            Values::Words { .. } => 2 * count,
            Values::Tens { .. } => count.div_ceil(3) * 4,
            Values::HighAndLow => count.div_ceil(32) * 40,
            Values::HighRow(bits) => count + (count * usize::from(bits - 8)).div_ceil(8),
            Values::TensWithoutGaps => (10 * count).div_ceil(8),
            Values::Masks { bytes, .. } => count / 3 * bytes,
        }
    }
}

/// Pixels that lie next to each other share a group of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Groups {
    pub chroma: ChromaFormat,
    /// The number of values in a group.
    pub size: usize,
    /// Which of them belong to each plane. This tells how many pixels there are too.
    pub places: &'static [&'static [usize]],
}

impl Groups {
    pub fn pixels(&self) -> usize {
        self.places[0].len()
    }
}

/// Where the rows of [`Groups`] are in a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rows {
    /// One after another.
    Tight,
    /// The same, or with a multiple of four bytes for each if the packet is large enough.
    Aligned,
    /// With a multiple of as many bytes.
    Multiple(usize),
    /// One after another at the end of the packet.
    AtEnd,
    /// `v210`, which should have a multiple of 128 bytes.
    V210,
    /// `012v`.
    Zero12v,
    /// Avid 1:1, which can have fields.
    AvidOneToOne,
    /// Avid Meridien, which has fields.
    Meridien,
    /// Forward Uncompressed, where each field has a header.
    Forward,
    /// Matrox, where the configuration tells it.
    Matrox,
}

/// How a picture is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Groups(Groups, Rows),
    /// One plane after another. In some formats Cr comes before Cb.
    Planes {
        chroma: ChromaFormat,
        count: usize,
        cr_first: bool,
    },
    /// A plane with Y, and then one with Cb and Cr in turn.
    TwoPlanes {
        chroma: ChromaFormat,
        cr_first: bool,
        /// Whether a row can have a multiple of four bytes.
        can_align: bool,
    },
    /// Numbers of colors with this many bits.
    Numbers(u16),
    /// Two rows of 4:2:0 at once.
    PairsOfRows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    pub kind: Kind,
    pub values: Values,
    pub is_rgb: bool,
    pub is_full_range: bool,
    /// Whether the last row is first.
    pub is_upside_down: bool,
    /// Whether 0 stands for no color in Cb and Cr, and not 128.
    pub is_signed: bool,
    /// Whether the samples are for HD, as BT.709 has them.
    pub is_hd: bool,
}

impl Layout {
    const fn new(kind: Kind, values: Values) -> Layout {
        Layout {
            kind,
            values,
            is_rgb: false,
            is_full_range: false,
            is_upside_down: false,
            is_signed: false,
            is_hd: false,
        }
    }

    const fn rgb(self) -> Layout {
        Layout {
            is_rgb: true,
            is_full_range: true,
            ..self
        }
    }

    const fn full_range(self) -> Layout {
        Layout {
            is_full_range: true,
            ..self
        }
    }

    const fn upside_down(self) -> Layout {
        Layout {
            is_upside_down: true,
            ..self
        }
    }
}

const fn groups(
    chroma: ChromaFormat,
    size: usize,
    places: &'static [&'static [usize]],
    rows: Rows,
) -> Kind {
    let groups = Groups {
        chroma,
        size,
        places,
    };
    Kind::Groups(groups, rows)
}

const YUYV: Groups = Groups {
    chroma: Yuv422,
    size: 4,
    places: &[&[0, 2], &[1], &[3]],
};
const UYVY: Groups = Groups {
    chroma: Yuv422,
    size: 4,
    places: &[&[1, 3], &[0], &[2]],
};
const GRAY: Kind = groups(Gray, 1, &[&[0]], Rows::Aligned);
/// Red, green and blue, which are the values of [`Values::Masks`] and [`Values::Tens`] too.
const RGB: Kind = groups(Yuv444, 3, &[&[1], &[2], &[0]], Rows::Aligned);
const BGR: Kind = groups(Yuv444, 3, &[&[1], &[0], &[2]], Rows::Aligned);

/// Two bytes with 16 bits.
const fn words(is_big: bool) -> Values {
    Values::Words {
        is_big,
        drop: 0,
        bits: 16,
    }
}

/// Two bytes where only the highest 10 bits have a meaning.
const HIGH_TENS: Values = Values::Words {
    is_big: false,
    drop: 6,
    bits: 10,
};

/// Values for planes: samples with more than 8 bits are in the lowest bits of two bytes.
fn depth(bits: u8, is_big: bool) -> Option<Values> {
    Some(match bits {
        8 => Values::Bytes,
        9 | 10 | 12 | 14 | 16 => Values::Words {
            is_big,
            drop: 0,
            bits,
        },
        _ => return None,
    })
}

/// Red, green and blue as parts of a number.
fn masks(is_big: bool, bytes: usize, masks: [u32; 3]) -> Layout {
    // As in FFmpeg, only some of these can have larger rows.
    let can_align = masks == MASKS_555 || masks == MASKS_565 && !is_big;
    let rows = if can_align {
        Rows::Aligned
    } else {
        Rows::Tight
    };
    masks_with(is_big, bytes, masks, rows)
}

const RGB_GROUPS: &[&[usize]] = &[&[1], &[2], &[0]];

fn masks_with(is_big: bool, bytes: usize, masks: [u32; 3], rows: Rows) -> Layout {
    let values = Values::Masks {
        is_big,
        bytes,
        masks,
    };
    Layout::new(groups(Yuv444, 3, RGB_GROUPS, rows), values).rgb()
}

const MASKS_555: [u32; 3] = [0x7c00, 0x3e0, 0x1f];
const MASKS_565: [u32; 3] = [0xf800, 0x7e0, 0x1f];
const MASKS_444: [u32; 3] = [0xf00, 0xf0, 0xf];

/// Four bytes for a pixel. The places are those of red, green, blue and how opaque it is, if it
/// has that.
fn four(places: &'static [&'static [usize]]) -> Layout {
    Layout::new(groups(Yuv444, 4, places, Rows::Tight), Values::Bytes).rgb()
}

const RGBA: &[&[usize]] = &[&[1], &[2], &[0], &[3]];
const BGRA: &[&[usize]] = &[&[1], &[0], &[2], &[3]];
const ARGB: &[&[usize]] = &[&[2], &[3], &[1], &[0]];
const ABGR: &[&[usize]] = &[&[2], &[1], &[3], &[0]];

/// The layouts of bitmaps in Windows, which AVI files have without any name.
fn bitmap(bits: u16, config: &[u8], has_masks: bool) -> Option<Layout> {
    let layout = match bits {
        // The masks are after the header.
        16 | 32 if has_masks && config.len() >= 12 => {
            let words = config.as_chunks().0;
            let word = |at: usize| u32::from_le_bytes(words[at]);
            let colors = [word(0), word(1), word(2)];
            masks_with(false, usize::from(bits / 8), colors, Rows::Aligned)
        }
        16 if has_masks => masks(false, 2, MASKS_565),
        1 | 2 | 4 | 8 => Layout::new(Kind::Numbers(bits), Values::Bytes).rgb(),
        15 | 16 => masks(false, 2, MASKS_555),
        // The container does not say, and this is what most files have.
        0 | 24 => Layout::new(BGR, Values::Bytes).rgb(),
        // The last byte means nothing, and mostly it is 0.
        32 => four(&BGRA_COLORS),
        _ => return None,
    };
    Some(layout)
}

const BGRA_COLORS: [&[usize]; 3] = [BGRA[0], BGRA[1], BGRA[2]];
const RGBA_COLORS: [&[usize]; 3] = [RGBA[0], RGBA[1], RGBA[2]];
const ARGB_COLORS: [&[usize]; 3] = [ARGB[0], ARGB[1], ARGB[2]];
const ABGR_COLORS: [&[usize]; 3] = [ABGR[0], ABGR[1], ABGR[2]];

/// The layouts of QuickTime, which the depth tells apart.
fn quicktime(bits: u16) -> Option<Layout> {
    Some(match bits {
        1 | 2 | 4 | 8 | 33 | 34 | 36 | 40 => Layout::new(Kind::Numbers(bits), Values::Bytes).rgb(),
        16 => masks(true, 2, MASKS_555),
        0 | 24 => Layout::new(RGB, Values::Bytes).rgb(),
        32 => four(ARGB),
        _ => return None,
    })
}

/// Pinnacle TARGA CineWave. Only 14 bits are used.
pub(super) const CINE_WAVE: Layout = Layout::new(
    Kind::Groups(
        Groups {
            chroma: Yuv422,
            size: 4,
            places: &[&[1, 3], &[0], &[2]],
        },
        Rows::Multiple(16),
    ),
    Values::Words {
        is_big: false,
        drop: 0,
        bits: 14,
    },
);

/// The layouts of DNxUncompressed, which have names of their own.
pub(super) fn find_dnx(name: [u8; 4]) -> Option<Layout> {
    let values = match &name[2..] {
        b"08" => Values::Bytes,
        b"10" => Values::HighRow(10),
        b"12" => Values::HighRow(12),
        _ => return None,
    };
    match &name[..2] {
        b"y2" => Some(Layout::new(Kind::Groups(UYVY, Rows::Tight), values)),
        b"rg" => {
            let kind = groups(Yuv444, 3, RGB_GROUPS, Rows::Tight);
            let layout = Layout::new(kind, values).rgb();
            // Files have values from 16 to 235, as Y has them.
            Some(Layout {
                is_full_range: false,
                ..layout
            })
        }
        _ => None,
    }
}

/// Finds the layout for the name in the container and the number of bits per pixel.
pub(super) fn find(fourcc: [u8; 4], bits: u16, config: &[u8]) -> Option<Layout> {
    let planes = |chroma, count| Kind::Planes {
        chroma,
        count,
        cr_first: false,
    };
    let bytes = |kind| Layout::new(kind, Values::Bytes);
    let yuv = |chroma| bytes(planes(chroma, 3));
    let yvu = |chroma| {
        bytes(Kind::Planes {
            chroma,
            count: 3,
            cr_first: true,
        })
    };
    let two = |chroma, cr_first, values| {
        Layout::new(
            Kind::TwoPlanes {
                chroma,
                cr_first,
                can_align: &fourcc == b"NV12",
            },
            values,
        )
    };
    let yuyv = bytes(Kind::Groups(YUYV, Rows::Tight));
    let uyvy = |rows| bytes(Kind::Groups(UYVY, rows));
    let tens = |rows, is_big, from_top, skip| {
        let values = Values::Tens {
            is_big,
            from_top,
            skip,
        };
        Layout::new(Kind::Groups(UYVY, rows), values)
    };
    let rgb_tens = |kind, rows, is_big, skip| {
        let Kind::Groups(groups, _) = kind else {
            unreachable!("these are groups");
        };
        let values = Values::Tens {
            is_big,
            from_top: is_big,
            skip,
        };
        Layout::new(Kind::Groups(groups, rows), values).rgb()
    };
    let deep = |chroma, bits, is_big| Layout::new(planes(chroma, 3), words_with(bits, is_big));
    Some(match &fourcc {
        b"\0\0\0\0" | b"DIB " | b"RGB " | b"WRAW" => bitmap(bits, config, false)?.upside_down(),
        b"\x03\0\0\0" => bitmap(bits, config, true)?.upside_down(),
        b"raw " | b"NO16" => quicktime(bits)?,
        // 4:2:2 with a byte for each sample
        b"YUY2" | b"Y422" | b"V422" | b"VYUY" | b"YUNV" | b"YUYV" | b"yuvs" | b"DVOO" => yuyv,
        b"yuv2" => Layout {
            is_signed: true,
            ..yuyv
        },
        b"YVYU" => bytes(groups(Yuv422, 4, &[&[0, 2], &[3], &[1]], Rows::Tight)),
        b"UYVY" if bits == 20 => {
            Layout::new(Kind::Groups(UYVY, Rows::Tight), Values::TensWithoutGaps)
        }
        b"UYVY" | b"UYNV" | b"UYNY" | b"uyv1" | b"2Vu1" | b"VDTZ" | b"auv2" | b"2vuy" | b"2Vuy"
        | b"bxyv" => uyvy(Rows::Tight),
        b"HDYC" => Layout {
            is_hd: true,
            ..uyvy(Rows::Tight)
        },
        b"cyuv" => uyvy(Rows::Tight).upside_down(),
        b"AV1x" | b"AVup" => uyvy(Rows::AtEnd),
        b"AVRn" | b"AVRN" => uyvy(Rows::AvidOneToOne),
        b"AVUI" => uyvy(Rows::Meridien),
        b"FRWU" => uyvy(Rows::Forward),
        b"M101" | b"M102" => match config.get(8)? {
            8 => bytes(Kind::Groups(YUYV, Rows::Matrox)),
            10 => Layout::new(Kind::Groups(YUYV, Rows::Matrox), Values::HighAndLow),
            _ => return None,
        },
        // 4:2:2 with 10 bits or more
        b"v210" | b"C210" | b"bxy2" => tens(Rows::V210, false, false, 0),
        b"v21x" => tens(Rows::Tight, true, true, 0),
        b"012v" | b"a12v" => tens(Rows::Zero12v, false, false, 0),
        b"Y210" => Layout::new(Kind::Groups(YUYV, Rows::Tight), HIGH_TENS),
        b"Y216" => Layout::new(Kind::Groups(YUYV, Rows::Tight), words(false)),
        // 4:4:4
        b"v308" => bytes(groups(Yuv444, 3, &[&[1], &[2], &[0]], Rows::Tight)),
        b"v408" => bytes(groups(Yuv444, 4, &[&[1], &[0], &[2], &[3]], Rows::Tight)),
        b"y408" => bytes(groups(Yuv444, 4, &[&[1], &[2], &[3], &[0]], Rows::Tight)),
        b"AYUV" => bytes(groups(Yuv444, 4, &[&[2], &[1], &[0], &[3]], Rows::Tight)),
        b"v410" | b"Y410" => {
            let skip = if &fourcc == b"v410" { 2 } else { 0 };
            let kind = groups(Yuv444, 3, &[&[1], &[0], &[2]], Rows::Tight);
            let values = Values::Tens {
                is_big: false,
                from_top: false,
                skip,
            };
            Layout::new(kind, values)
        }
        b"Y416" => Layout::new(
            groups(Yuv444, 4, &[&[1], &[0], &[2]], Rows::Tight),
            words(false),
        ),
        // Fewer colors
        b"Y411" => bytes(groups(Yuv411, 6, &[&[1, 2, 4, 5], &[0], &[3]], Rows::Tight)),
        b"Y41P" => {
            let places: &[&[usize]] = &[&[1, 3, 5, 7, 8, 9, 10, 11], &[0, 4], &[2, 6]];
            bytes(groups(Yuv411, 12, places, Rows::Tight)).upside_down()
        }
        b"yuv4" => Layout {
            is_signed: true,
            ..bytes(Kind::PairsOfRows)
        },
        // Planes
        b"I420" | b"IYUV" | b"R420" => yuv(Yuv420),
        b"YV12" | b"yv12" => yvu(Yuv420),
        b"J420" => yuv(Yuv420).full_range(),
        b"YUV9" | b"I410" => yuv(Yuv410),
        b"YVU9" => yvu(Yuv410),
        b"Y41B" | b"I411" | b"411P" | b"R411" => yuv(Yuv411),
        b"Y42B" | b"P422" | b"I422" | b"422P" => yuv(Yuv422),
        b"YV16" => yvu(Yuv422),
        b"J422" => yuv(Yuv422).full_range(),
        b"I440" | b"440P" => yuv(Yuv440),
        b"J440" => yuv(Yuv440).full_range(),
        b"I444" | b"444P" => yuv(Yuv444),
        b"YV24" => yvu(Yuv444),
        b"J444" => yuv(Yuv444).full_range(),
        b"YUVA" => bytes(planes(Yuv444, 4)),
        b"I40A" => bytes(planes(Yuv420, 4)),
        b"I42A" => bytes(planes(Yuv422, 4)),
        [
            b'I',
            chroma @ (b'0' | b'2' | b'4'),
            bits @ (b'9' | b'A' | b'C' | b'F'),
            end @ (b'L' | b'B'),
        ] => {
            let chroma = [Yuv420, Yuv422, Yuv444][usize::from((chroma - b'0') / 2)];
            let bits = match bits {
                b'9' => 9,
                b'A' => 10,
                b'C' => 12,
                _ => 16,
            };
            deep(chroma, bits, *end == b'B')
        }
        b"NV12" => two(Yuv420, false, Values::Bytes),
        b"NV21" => two(Yuv420, true, Values::Bytes),
        b"NV16" => two(Yuv422, false, Values::Bytes),
        b"P010" => two(Yuv420, false, HIGH_TENS),
        b"P016" => two(Yuv420, false, words(false)),
        b"P210" => two(Yuv422, false, HIGH_TENS),
        b"P216" => two(Yuv422, false, words(false)),
        // Gray
        b"Y800" | b"Y8  " | b"GREY" => bytes(GRAY),
        b"b16g" => Layout::new(groups(Gray, 1, &[&[0]], Rows::Tight), words(true)).full_range(),
        // Red, green and blue
        b"L555" | b"RV15" => masks(false, 2, MASKS_555),
        b"L565" | b"RV16" => masks(false, 2, MASKS_565),
        b"B565" => masks(true, 2, MASKS_565),
        b"RGB2" => masks(false, 1, [0xe0, 0x1c, 3]),
        b"24BG" | b"bxbg" | b"RV24" => bytes(BGR).rgb(),
        b"bxrg" => bytes(RGB).rgb(),
        b"RGBA" | b"AV32" => four(RGBA),
        b"BGRA" => four(BGRA),
        b"ARGB" => four(ARGB),
        b"ABGR" => four(ABGR),
        b"RV32" => four(&BGRA_COLORS),
        b"b48r" => {
            let kind = groups(Yuv444, 3, &[&[1], &[2], &[0]], Rows::Tight);
            Layout::new(kind, words(true)).rgb()
        }
        b"b64a" => Layout::new(groups(Yuv444, 4, ARGB, Rows::Tight), words(true)).rgb(),
        b"r210" => rgb_tens(RGB, Rows::Multiple(256), true, 2),
        b"r10k" => rgb_tens(RGB, Rows::Tight, false, 0),
        b"R10k" | b"R10g" => {
            // Files for the other byte order have a header of DPX.
            let is_little = config.get(4..8) == Some(b"DpxE") && config.get(11) == Some(&0);
            match is_little {
                true => rgb_tens(BGR, Rows::Tight, false, 2),
                false => rgb_tens(RGB, Rows::Tight, true, 0),
            }
        }
        b"AVrp" | b"SUDS" => rgb_tens(BGR, Rows::Multiple(256), false, 2),
        _ => return find_nut(fourcc),
    })
}

fn words_with(bits: u8, is_big: bool) -> Values {
    depth(bits, is_big).expect("this is one of the usual numbers")
}

/// The names that NUT files have for everything else, and MKV files from FFmpeg too. The order of
/// the four characters tells that of the bytes.
fn find_nut(fourcc: [u8; 4]) -> Option<Layout> {
    let mut reversed = fourcc;
    reversed.reverse();
    let names = [(fourcc, false), (reversed, true)];
    names.into_iter().find_map(|(name, is_big)| {
        let chroma = |code| match code {
            0 => Some(Yuv444),
            10 => Some(Yuv422),
            11 => Some(Yuv420),
            _ => None,
        };
        let planes = |chroma, count| Kind::Planes {
            chroma,
            count,
            cr_first: false,
        };
        Some(match name {
            [b'Y', b'1', 0, bits] => Layout::new(planes(Gray, 1), depth(bits, is_big)?),
            [b'Y', b'2', 0, 8] if !is_big => {
                let kind = groups(Gray, 2, &[&[0], &[1]], Rows::Tight);
                Layout::new(kind, Values::Bytes)
            }
            [b'Y', count @ (b'3' | b'4'), code, bits] => {
                let kind = planes(chroma(code)?, usize::from(count - b'0'));
                Layout::new(kind, depth(bits, is_big)?)
            }
            [b'G', count @ (b'3' | b'4'), 0, bits] => {
                let kind = planes(Yuv444, usize::from(count - b'0'));
                Layout::new(kind, depth(bits, is_big)?).rgb()
            }
            [b'R', b'G', b'B', bits @ (12 | 15 | 16)] => {
                let bits = [MASKS_444, MASKS_555, MASKS_565][usize::from(bits / 15 + bits / 16)];
                masks(is_big, 2, bits)
            }
            [b'B', b'G', b'R', bits @ (12 | 15 | 16)] => {
                let [red, green, blue] =
                    [MASKS_444, MASKS_555, MASKS_565][usize::from(bits / 15 + bits / 16)];
                masks(is_big, 2, [blue, green, red])
            }
            [b'R', b'G', b'B', 24] if !is_big => Layout::new(RGB, Values::Bytes).rgb(),
            [b'B', b'G', b'R', 24] if !is_big => Layout::new(BGR, Values::Bytes).rgb(),
            _ if matches!(name[3], 48 | 64) => {
                // Here only the number changes its place.
                let colors = match is_big {
                    true => [name[2], name[1], name[0]],
                    false => [name[0], name[1], name[2]],
                };
                let (size, places): (_, &[&[usize]]) = match (&colors, name[3]) {
                    (b"RGB", 48) => (3, &RGBA_COLORS),
                    (b"BGR", 48) => (3, &BGRA_COLORS),
                    (b"RBA", 64) => (4, RGBA),
                    (b"BRA", 64) => (4, BGRA),
                    _ => return None,
                };
                Layout::new(groups(Yuv444, size, places, Rows::Tight), words(is_big)).rgb()
            }
            [b'R', b'G', b'B', 0] => match is_big {
                false => four(&RGBA_COLORS),
                true => four(&ABGR_COLORS),
            },
            [b'B', b'G', b'R', 0] => match is_big {
                false => four(&BGRA_COLORS),
                true => four(&ARGB_COLORS),
            },
            [b'P', b'A', b'L', bits @ (1 | 2 | 4 | 8)] if !is_big => {
                Layout::new(Kind::Numbers(bits.into()), Values::Bytes).rgb()
            }
            _ => return None,
        })
    })
}
