//! What both formats have: codes and the order of macroblocks.

/// Which blocks of a macroblock are stored: the code, its length, and a bit for each of the four
/// blocks of luma.
pub const CODED: [(u32, u8, u16); 16] = [
    (0x0, 2, 15),
    (0x4, 4, 0),
    (0x5, 4, 14),
    (0x6, 4, 13),
    (0x7, 4, 11),
    (0x8, 4, 7),
    (0x9, 4, 3),
    (0xa, 4, 12),
    (0xb, 4, 5),
    (0xc, 4, 10),
    (0x1a, 5, 9),
    (0x1b, 5, 6),
    (0x1c, 5, 1),
    (0x1d, 5, 2),
    (0x1e, 5, 4),
    (0x1f, 5, 8),
];

/// Some codes for coefficients. Each tells how many zeros come first, and the value.
pub enum Codes {
    /// The number of zeros is in the upper byte, and the value without its sign in the lower one.
    /// Each has one more code with the sign, unless the value is 0. 64 zeros end a block.
    Some(&'static [u16]),
    /// All values up to this one, without zeros before them.
    Values(u16),
    /// 0 to 63 zeros, with a value that is zero too.
    Zeros,
}

/// No stream has this.
pub const INVALID: u16 = 0xff00;

/// The codes of HQ and HQA with their lengths. Each code is one higher than the one before.
pub const HQ_COEFFICIENTS: &[(u8, Codes)] = &[
    (3, Codes::Some(&[0x0001])),
    (4, Codes::Some(&[0x0002, 0x4000])),
    (5, Codes::Some(&[0x0101, 0x0003, 0x0004])),
    (6, Codes::Some(&[0x0201, 0x0102, 0x0005, 0x0006])),
    (7, Codes::Some(&[0x0301, 0x0401, 0x0007, 0x0008])),
    (
        8,
        Codes::Some(&[
            0x0501, 0x0601, 0x0202, 0x0103, 0x0104, 0x0009, 0x000a, 0x000b,
        ]),
    ),
    (
        9,
        Codes::Some(&[
            0x0701, 0x0801, 0x0901, 0x0a01, 0x0302, 0x0402, 0x0203, 0x0105, 0x0106, 0x0107, 0x000c,
            0x000d, 0x000e, 0x000f, 0x0010, 0x0011,
        ]),
    ),
    (
        10,
        Codes::Some(&[
            0x0b01, 0x0c01, 0x0d01, 0x0e01, 0x0502, 0x0602, 0x0303, 0x0403, 0x0204, 0x0205, 0x0108,
            0x0012, 0x0013, 0x0014, 0x0015, 0x0016,
        ]),
    ),
    (
        11,
        Codes::Some(&[
            0x0503, 0x0304, 0x0305, 0x0206, 0x0109, 0x010a, 0x010b, 0x0000, 0x0100,
        ]),
    ),
    (
        12,
        Codes::Some(&[
            0x0603, 0x0404, 0x0306, 0x010c, 0x010d, 0x010e, 0x0200, 0x0300, 0x0400, 0x0500,
        ]),
    ),
    (
        13,
        Codes::Some(&[
            0x0702, 0x0802, 0x0902, 0x0a02, 0x0703, 0x0803, 0x0405, 0x0307, 0x0207, 0x0208, 0x0209,
            0x020a, 0x020b, 0x010f, 0x0110, 0x0111,
        ]),
    ),
    (13, Codes::Zeros),
    (16, Codes::Some(&[0x0000, 0xff00])),
    (16, Codes::Values(255)),
];

/// The codes of HQX, for quantizers below 8, 16, 32, 64 and 128, and for the others.
pub const HQX_COEFFICIENTS: [&[(u8, Codes)]; 6] = [
    &[
        (4, Codes::Some(&[0x0001, 0x0002])),
        (5, Codes::Some(&[0x0003, 0x0004, 0x0101])),
        (6, Codes::Some(&[0x0005, 0x0006, 0x0007, 0x0008])),
        (13, Codes::Some(&[0x0000])),
        (14, Codes::Values(255)),
        (5, Codes::Some(&[0x4000])),
        (
            7,
            Codes::Some(&[
                0x0009, 0x000a, 0x000b, 0x000c, 0x000d, 0x000e, 0x0102, 0x0201,
            ]),
        ),
        (
            8,
            Codes::Some(&[
                0x000f, 0x0010, 0x0011, 0x0012, 0x0013, 0x0014, 0x0015, 0x0103, 0x0104, 0x0301,
                0x0401, 0x0000,
            ]),
        ),
        (
            9,
            Codes::Some(&[
                0x0016, 0x0017, 0x0018, 0x0019, 0x001a, 0x001b, 0x001c, 0x001d, 0x001e, 0x001f,
                0x0020, 0x0021, 0x0105, 0x0106, 0x0202, 0x0501, 0x0601,
            ]),
        ),
        (
            10,
            Codes::Some(&[
                0x0022, 0x0023, 0x0024, 0x0025, 0x0026, 0x0027, 0x0028, 0x0029, 0x002a, 0x002b,
                0x002c, 0x002d, 0x002e, 0x002f, 0x0030, 0x0031, 0x0032,
            ]),
        ),
        (9, Codes::Some(&[0x0100])),
        (10, Codes::Some(&[0x0107, 0x0108, 0x0109, 0x010a])),
        (9, Codes::Some(&[0x0200])),
        (10, Codes::Some(&[0x0203])),
        (9, Codes::Some(&[0x0300])),
        (10, Codes::Some(&[0x0302, 0x0701, 0x0801])),
        (15, Codes::Zeros),
        (
            11,
            Codes::Some(&[
                0x0033, 0x0034, 0x0035, 0x0036, 0x0037, 0x0038, 0x0039, 0x003a, 0x003b, 0x003c,
                0x003d, 0x003e, 0x003f, 0x010b, 0x010c, 0x010d, 0x010e, 0x0204, 0x0205, 0x0206,
                0x0303,
            ]),
        ),
        (10, Codes::Some(&[0x0400])),
        (11, Codes::Some(&[0x0402])),
        (10, Codes::Some(&[0x0500, 0x0600])),
        (11, Codes::Some(&[0x0901, 0x0a01])),
        (
            12,
            Codes::Some(&[
                0x010f, 0x0110, 0x0111, 0x0112, 0x0207, 0x0208, 0x0209, 0x020a, 0x0304, 0x0305,
                0x0306, 0x0502,
            ]),
        ),
        (11, Codes::Some(&[0x0700, 0x0800, 0x0900, 0x0a00])),
        (12, Codes::Some(&[0x0b01, 0x0c01, 0x0d01, 0x0e01])),
        (13, Codes::Some(&[0x0113, 0x0114, 0x0403, 0x0602])),
    ],
    &[
        (4, Codes::Some(&[0x0001, 0x0002])),
        (5, Codes::Some(&[0x0003, 0x0004])),
        (4, Codes::Some(&[0x4000])),
        (
            6,
            Codes::Some(&[0x0005, 0x0006, 0x0007, 0x0008, 0x0101, 0x0102]),
        ),
        (
            7,
            Codes::Some(&[0x0009, 0x000a, 0x000b, 0x000c, 0x0103, 0x0104, 0x0201]),
        ),
        (14, Codes::Some(&[0x0000])),
        (15, Codes::Values(255)),
        (
            8,
            Codes::Some(&[
                0x000d, 0x000e, 0x000f, 0x0010, 0x0011, 0x0012, 0x0105, 0x0106, 0x0202, 0x0301,
                0x0000,
            ]),
        ),
        (
            9,
            Codes::Some(&[
                0x0013, 0x0014, 0x0015, 0x0016, 0x0017, 0x0018, 0x0019, 0x0107, 0x0108, 0x0203,
                0x0302, 0x0401, 0x0501,
            ]),
        ),
        (
            10,
            Codes::Some(&[
                0x001a, 0x001b, 0x001c, 0x001d, 0x001e, 0x001f, 0x0020, 0x0021, 0x0022, 0x0023,
                0x0024,
            ]),
        ),
        (9, Codes::Some(&[0x0100])),
        (10, Codes::Some(&[0x0109, 0x010a, 0x010b, 0x010c])),
        (9, Codes::Some(&[0x0200])),
        (10, Codes::Some(&[0x0204, 0x0205, 0x0206])),
        (9, Codes::Some(&[0x0300])),
        (10, Codes::Some(&[0x0303, 0x0304])),
        (9, Codes::Some(&[0x0400])),
        (10, Codes::Some(&[0x0402])),
        (9, Codes::Some(&[0x0500])),
        (10, Codes::Some(&[0x0601, 0x0701, 0x0801])),
        (
            11,
            Codes::Some(&[
                0x0025, 0x0026, 0x0027, 0x0028, 0x0029, 0x002a, 0x002b, 0x002c, 0x002d, 0x002e,
                0x002f, 0x0030, 0x010d, 0x010e, 0x010f, 0x0110, 0x0207, 0x0208, 0x0305, 0x0306,
                0x0403, 0x0404, 0x0502,
            ]),
        ),
        (10, Codes::Some(&[0x0600])),
        (11, Codes::Some(&[0x0602])),
        (10, Codes::Some(&[0x0700, 0x0800, 0x0900])),
        (11, Codes::Some(&[0x0901, 0x0a01, 0x0b01, 0x0c01])),
        (
            12,
            Codes::Some(&[
                0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037, 0x0038, 0x0039, 0x003a,
                0x003b, 0x003c, 0x003d, 0x003e, 0x003f, 0x0111, 0x0112, 0x0113, 0x0114, 0x0115,
                0x0116, 0x0117, 0x0118, 0x0209, 0x020a, 0x020b, 0x020c, 0x0307, 0x0308, 0x0405,
                0x0406, 0x0503, 0x0504, 0x0505, 0x0506, 0x0603, 0x0604, 0x0702, 0x0802, 0x0902,
            ]),
        ),
        (11, Codes::Some(&[0x0a00])),
        (12, Codes::Some(&[0x0a02])),
        (11, Codes::Some(&[0x0b00, 0x0c00, 0x0d00])),
        (12, Codes::Some(&[0x0d01, 0x0e01])),
        (17, Codes::Zeros),
        (
            13,
            Codes::Some(&[
                0x0119, 0x011a, 0x011b, 0x011c, 0x011d, 0x011e, 0x011f, 0x0120, 0x020d, 0x020e,
                0x020f, 0x0210, 0x0309, 0x030a, 0x030b, 0x0407, 0x0703, 0x0704, 0x0803, 0x0804,
                0x0903, 0x0b02, 0x0c02,
            ]),
        ),
        (12, Codes::Some(&[0x0e00])),
    ],
    &[
        (3, Codes::Some(&[0x0001])),
        (4, Codes::Some(&[0x0002])),
        (5, Codes::Some(&[0x0003, 0x0004, 0x0101])),
        (4, Codes::Some(&[0x4000])),
        (6, Codes::Some(&[0x0005, 0x0006, 0x0102, 0x0201])),
        (
            7,
            Codes::Some(&[0x0007, 0x0008, 0x0009, 0x0103, 0x0301, 0x0401]),
        ),
        (
            8,
            Codes::Some(&[0x000a, 0x000b, 0x000c, 0x0104, 0x0202, 0x0501, 0x0601]),
        ),
        (
            9,
            Codes::Some(&[
                0x000d, 0x000e, 0x000f, 0x0010, 0x0011, 0x0105, 0x0302, 0x0701, 0x0801, 0x0901,
                0x0a01, 0x0000,
            ]),
        ),
        (
            10,
            Codes::Some(&[
                0x0012, 0x0013, 0x0014, 0x0015, 0x0016, 0x0106, 0x0107, 0x0203, 0x0402, 0x0502,
                0x0b01, 0x0c01, 0x0d01,
            ]),
        ),
        (15, Codes::Zeros),
        (16, Codes::Some(&[0x0000])),
        (17, Codes::Values(127)),
        (
            11,
            Codes::Some(&[
                0x0017, 0x0018, 0x0019, 0x001a, 0x001b, 0x001c, 0x0108, 0x0109, 0x0204, 0x0303,
                0x0403, 0x0602, 0x0702,
            ]),
        ),
        (
            12,
            Codes::Some(&[0x001d, 0x001e, 0x001f, 0x0020, 0x0021, 0x0022, 0x0023]),
        ),
        (11, Codes::Some(&[0x0100])),
        (12, Codes::Some(&[0x010a, 0x010b, 0x010c])),
        (11, Codes::Some(&[0x0200])),
        (12, Codes::Some(&[0x0205])),
        (11, Codes::Some(&[0x0300])),
        (
            12,
            Codes::Some(&[0x0304, 0x0503, 0x0802, 0x0902, 0x0e01, 0x0f01]),
        ),
        (
            13,
            Codes::Some(&[
                0x0024, 0x0025, 0x0026, 0x0027, 0x0028, 0x010d, 0x010e, 0x010f, 0x0206, 0x0207,
                0x0305,
            ]),
        ),
        (12, Codes::Some(&[0x0400])),
        (13, Codes::Some(&[0x0404])),
        (12, Codes::Some(&[0x0500, 0x0600])),
        (13, Codes::Some(&[0x0603])),
        (12, Codes::Some(&[0x0700])),
        (13, Codes::Some(&[0x0703, 0x0a02, 0x1001])),
    ],
    &[
        (3, Codes::Some(&[0x0001])),
        (4, Codes::Some(&[0x0002])),
        (3, Codes::Some(&[0x4000])),
        (5, Codes::Some(&[0x0003, 0x0101])),
        (6, Codes::Some(&[0x0004, 0x0005, 0x0102, 0x0201, 0x0301])),
        (7, Codes::Some(&[0x0006, 0x0007, 0x0103, 0x0401, 0x0501])),
        (
            8,
            Codes::Some(&[
                0x0008, 0x0009, 0x000a, 0x0104, 0x0202, 0x0601, 0x0701, 0x0801,
            ]),
        ),
        (
            9,
            Codes::Some(&[0x000b, 0x000c, 0x000d, 0x0105, 0x0302, 0x0901, 0x0a01]),
        ),
        (
            10,
            Codes::Some(&[
                0x000e, 0x000f, 0x0010, 0x0106, 0x0107, 0x0203, 0x0303, 0x0402, 0x0502, 0x0b01,
                0x0c01, 0x0d01,
            ]),
        ),
        (15, Codes::Zeros),
        (10, Codes::Some(&[0x0000])),
        (
            11,
            Codes::Some(&[
                0x0011, 0x0012, 0x0013, 0x0014, 0x0108, 0x0109, 0x0204, 0x0403, 0x0602, 0x0702,
                0x0802, 0x0e01,
            ]),
        ),
        (16, Codes::Some(&[0x0000])),
        (17, Codes::Values(63)),
        (12, Codes::Some(&[0x0015, 0x0016, 0x0017])),
        (11, Codes::Some(&[0x0100])),
        (12, Codes::Some(&[0x010a, 0x010b])),
        (11, Codes::Some(&[0x0200])),
        (12, Codes::Some(&[0x0205, 0x0206])),
        (11, Codes::Some(&[0x0300])),
        (12, Codes::Some(&[0x0304])),
        (11, Codes::Some(&[0x0400])),
        (12, Codes::Some(&[0x0503, 0x0603, 0x0902, 0x0f01])),
        (
            13,
            Codes::Some(&[0x0018, 0x0019, 0x001a, 0x010c, 0x010d, 0x0305, 0x0404]),
        ),
        (12, Codes::Some(&[0x0500])),
        (13, Codes::Some(&[0x0504])),
        (12, Codes::Some(&[0x0600, 0x0700])),
        (13, Codes::Some(&[0x0703])),
        (12, Codes::Some(&[0x0800])),
        (13, Codes::Some(&[0x0803])),
        (12, Codes::Some(&[0x0900])),
        (13, Codes::Some(&[0x1001])),
    ],
    &[
        (3, Codes::Some(&[0x0001])),
        (2, Codes::Some(&[0x4000])),
        (4, Codes::Some(&[0x0002])),
        (5, Codes::Some(&[0x0003, 0x0101])),
        (6, Codes::Some(&[0x0004, 0x0102, 0x0201])),
        (7, Codes::Some(&[0x0005, 0x0301, 0x0401])),
        (
            8,
            Codes::Some(&[0x0006, 0x0103, 0x0202, 0x0501, 0x0601, 0x0701]),
        ),
        (
            9,
            Codes::Some(&[0x0007, 0x0008, 0x0104, 0x0302, 0x0801, 0x0901]),
        ),
        (
            10,
            Codes::Some(&[
                0x0009, 0x000a, 0x0105, 0x0203, 0x0402, 0x0502, 0x0a01, 0x0b01,
            ]),
        ),
        (15, Codes::Zeros),
        (10, Codes::Some(&[0x0000])),
        (
            11,
            Codes::Some(&[
                0x000b, 0x000c, 0x0106, 0x0107, 0x0303, 0x0403, 0x0503, 0x0602, 0x0702, 0x0c01,
                0x0d01, 0x0e01,
            ]),
        ),
        (12, Codes::Some(&[0x000d, 0x000e])),
        (11, Codes::Some(&[0x0100])),
        (
            12,
            Codes::Some(&[0x0108, 0x0204, 0x0304, 0x0802, 0x0902, 0x0f01]),
        ),
        (16, Codes::Some(&[0x0000])),
        (17, Codes::Values(31)),
        (13, Codes::Some(&[0x000f, 0x0109, 0x010a])),
        (12, Codes::Some(&[0x0200])),
        (13, Codes::Some(&[0x0205])),
        (12, Codes::Some(&[0x0300])),
        (13, Codes::Some(&[0x0305])),
        (12, Codes::Some(&[0x0400])),
        (13, Codes::Some(&[0x0404])),
        (12, Codes::Some(&[0x0500])),
        (13, Codes::Some(&[0x0504])),
        (12, Codes::Some(&[0x0600])),
        (13, Codes::Some(&[0x0603, 0x0703, 0x1001, 0x1101])),
    ],
    &[
        (3, Codes::Some(&[0x0001])),
        (2, Codes::Some(&[0x4000])),
        (4, Codes::Some(&[0x0101])),
        (5, Codes::Some(&[0x0002])),
        (6, Codes::Some(&[0x0003, 0x0102, 0x0201, 0x0301, 0x0401])),
        (7, Codes::Some(&[0x0004, 0x0501, 0x0601, 0x0701])),
        (
            8,
            Codes::Some(&[0x0005, 0x0103, 0x0202, 0x0302, 0x0801, 0x0901]),
        ),
        (9, Codes::Some(&[0x0006, 0x0104, 0x0402, 0x0502, 0x0a01])),
        (10, Codes::Some(&[0x0007, 0x0105, 0x0203, 0x0303, 0x0602])),
        (15, Codes::Zeros),
        (
            11,
            Codes::Some(&[
                0x0106, 0x0107, 0x0403, 0x0503, 0x0702, 0x0802, 0x0902, 0x0b01, 0x0c01, 0x0d01,
                0x0000,
            ]),
        ),
        (
            12,
            Codes::Some(&[
                0x0008, 0x0009, 0x0108, 0x0204, 0x0304, 0x0603, 0x0e01, 0x0f01, 0x1001, 0x0100,
                0x0200, 0x0300,
            ]),
        ),
        (16, Codes::Some(&[0x0000])),
        (17, Codes::Values(15)),
    ],
];

/// The codes for the difference to the block before, for 9, 10 and 11 bits. Zero and the largest
/// number have one code each. Each other number has one that ends with 0, and the same with 1 at the
/// end is for its negative. Here are the numbers from 0 on: how many of them come in a row, the
/// length of their codes, and the first code. Each next one is two higher.
pub const HQX_DIFFERENCES: [&[(u16, u8, u16)]; 3] = [
    &[
        (1, 5, 0x10),
        (1, 5, 0x8),
        (10, 6, 0x22),
        (5, 7, 0x74),
        (8, 7, 0x0),
        (8, 8, 0x50),
        (16, 8, 0x20),
        (16, 9, 0xc0),
        (32, 10, 0x1c0),
        (32, 11, 0x6c0),
        (64, 12, 0xe00),
        (63, 13, 0x1f80),
        (1, 12, 0xfff),
    ],
    &[
        (1, 5, 0x14),
        (3, 6, 0x2a),
        (13, 7, 0x64),
        (16, 8, 0x40),
        (16, 8, 0x0),
        (16, 9, 0xc0),
        (32, 9, 0x40),
        (32, 10, 0x1c0),
        (64, 11, 0x400),
        (64, 12, 0xc00),
        (128, 12, 0x900),
        (127, 14, 0x3f00),
        (1, 13, 0x1fff),
    ],
    &[
        (1, 6, 0x32),
        (8, 7, 0x66),
        (8, 8, 0xf0),
        (16, 8, 0x40),
        (32, 9, 0xc0),
        (32, 9, 0x0),
        (32, 10, 0x200),
        (64, 10, 0x80),
        (64, 11, 0x480),
        (128, 12, 0xa00),
        (128, 13, 0x1800),
        (256, 13, 0x1600),
        (255, 15, 0x7600),
        (1, 14, 0x3bff),
    ],
];

/// A size that HQ can have.
pub struct Size {
    pub width: usize,
    pub height: usize,
    pub slices: usize,
    /// How many tiles there are next to each other and below each other.
    pub tiles: (usize, usize),
    /// Every other tile starts this much later.
    pub shift: usize,
    /// Whether the first row of every tile goes from left to right. If not, this depends on the
    /// row in the picture.
    pub starts_left: bool,
}

const fn size(
    (width, height): (usize, usize),
    slices: usize,
    tiles: (usize, usize),
    shift: usize,
    starts_left: bool,
) -> Size {
    Size {
        width,
        height,
        slices,
        tiles,
        shift,
        starts_left,
    }
}

/// The sizes by their number.
pub const SIZES: [Size; 22] = [
    size((160, 120), 8, (5, 2), 5, false),
    size((720, 480), 8, (5, 5), 31, false),
    size((720, 486), 8, (5, 3), 49, false),
    size((720, 576), 8, (5, 4), 40, true),
    size((960, 720), 12, (5, 5), 54, true),
    size((1280, 720), 16, (5, 5), 72, true),
    size((1280, 1080), 16, (5, 4), 136, true),
    size((1440, 1080), 16, (6, 4), 127, true),
    size((1920, 1080), 20, (6, 4), 170, true),
    size((640, 480), 8, (5, 5), 28, false),
    size((320, 240), 8, (5, 5), 6, false),
    size((160, 120), 8, (5, 2), 5, false),
    size((800, 600), 8, (5, 5), 35, false),
    size((352, 480), 8, (2, 10), 16, false),
    size((352, 240), 8, (2, 11), 5, false),
    size((352, 288), 8, (2, 9), 16, false),
    size((176, 144), 8, (1, 9), 5, false),
    size((1280, 1024), 16, (5, 4), 136, false),
    size((1280, 960), 16, (5, 5), 104, false),
    size((1024, 768), 16, (4, 6), 72, false),
    size((704, 480), 8, (4, 5), 38, false),
    size((704, 576), 8, (4, 6), 38, false),
];

/// The quantizers of HQ. A macroblock chooses four of them, and each block one of these.
pub const HQ_QUANTIZERS: [[u16; 4]; 16] = [
    [1, 2, 4, 8],
    [2, 4, 8, 16],
    [3, 6, 12, 24],
    [4, 8, 16, 32],
    [5, 10, 20, 40],
    [6, 12, 24, 48],
    [7, 14, 28, 56],
    [8, 16, 32, 64],
    [16, 32, 64, 128],
    [18, 36, 72, 144],
    [20, 40, 80, 160],
    [22, 44, 88, 176],
    [24, 48, 96, 192],
    [28, 56, 112, 224],
    [52, 104, 208, 416],
    [104, 208, 416, 416],
];

/// How much coefficients of luma and of Cb and Cr are multiplied with for a quantizer of 1, in the
/// order in which they are stored. 2^25 stands for 1. The first one has a fixed factor.
pub const HQ_FACTORS: [[u32; 64]; 2] = [
    [
        0, 372330674, 186165337, 372648311, 274357411, 372648311, 355102541, 273641326, 547282652,
        355102541, 301989879, 492541372, 544169482, 246270684, 301989879, 250453706, 221071337,
        489739597, 489739597, 442142674, 250453706, 762700160, 694778539, 876819563, 927903144,
        876819563, 347389270, 381350080, 203668224, 270770876, 706135527, 808844672, 808844672,
        706135527, 1083083502, 814672928, 1155665269, 1067695488, 651005303, 704643063, 651005303,
        533847744, 144458155, 290296764, 491126949, 566816282, 566816282, 982253898, 1161187063,
        1066812436, 871657330, 455701547, 435828663, 266703104, 467511168, 699124620, 1398249240,
        1870044682, 1512926799, 1071237347, 378231700, 581183479, 1162366958, 628328046,
    ],
    [
        0, 372330674, 186165337, 372648311, 274357411, 372648311, 493197974, 380057396, 760114791,
        493197974, 436207607, 684085239, 744652980, 342042615, 436207607, 342726125, 302518671,
        695945738, 695945738, 605037344, 342726125, 762700160, 694778539, 876819563, 927903144,
        876819563, 347389270, 381350080, 203668224, 270770876, 706135527, 808844672, 808844672,
        706135527, 1083083502, 814672928, 2337011988, 2159117543, 1302010615, 1409286135,
        1302010615, 1079558770, 292126496, 580593527, 992930570, 1133632564, 1133632564,
        1985861142, 2322374135, 4289021431, 3468469797, 1833163051, 1734234899, 1072255351,
        939651166, 1405383159, 2810766327, 3758604663, 3040400975, 2152302564, 760100244,
        1162366958, 2324733927, 1256656092,
    ],
];

/// How much coefficients of luma are multiplied with in HQX.
pub const HQX_LUMA: [u8; 64] = [
    16, 16, 16, 19, 19, 19, 42, 44, 16, 16, 19, 19, 19, 38, 43, 45, 16, 19, 19, 19, 40, 41, 45, 48,
    19, 19, 19, 40, 41, 42, 46, 49, 19, 19, 40, 41, 42, 43, 48, 101, 19, 38, 41, 42, 43, 44, 98,
    104, 42, 43, 45, 46, 48, 98, 109, 116, 44, 45, 48, 49, 101, 104, 116, 123,
];

/// How much coefficients of Cb and Cr are multiplied with in HQX.
pub const HQX_CHROMA: [u8; 64] = [
    16, 16, 19, 25, 26, 26, 42, 44, 16, 19, 25, 25, 26, 38, 43, 91, 19, 25, 26, 27, 40, 41, 91, 96,
    25, 25, 27, 40, 41, 84, 93, 197, 26, 26, 40, 41, 84, 86, 191, 203, 26, 38, 41, 84, 86, 177,
    197, 209, 42, 43, 91, 93, 191, 197, 219, 232, 44, 91, 96, 197, 203, 209, 232, 246,
];
