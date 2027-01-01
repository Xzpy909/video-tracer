//! RemotelyAnywhere. The data says the size and the kind of the pixels itself. There are always
//! two pictures: the one that is shown, and another one that parts of it are exchanged with.

use super::*;
use crate::inflate::inflate;

/// A picture that moves with the mouse: the size and the colors.
struct Cursor {
    size: (usize, usize),
    colors: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct RemotelyAnywhere {
    palette: Option<Box<Palette>>,
    /// The picture that is shown, and the other one.
    screens: Option<[Screen; 2]>,
    cursor: Option<Cursor>,
    place: (usize, usize),
    is_damaged: bool,
}

/// The first number of a part that says what the pixels are.
const INFO: u32 = 0x65;

fn number(data: &mut Bytes) -> Result<usize> {
    Ok(u32::from_le_bytes(data.array()?) as usize)
}

/// Takes the rest of a part, which can be packed.
fn rest(data: &Bytes, kind: usize, size: usize) -> Result<Vec<u8>> {
    let bytes = match kind {
        0 => data.0.get(..size).unwrap_or_default().to_vec(),
        1 => inflate(data.0, size)?,
        2 => return Err(Error::Unsupported("this way to pack the data")),
        _ => return Err(Error::Invalid("the way the data is packed")),
    };
    match bytes.len() == size {
        true => Ok(bytes),
        false => Err(Error::UnexpectedEnd),
    }
}

impl RemotelyAnywhere {
    fn screens(&mut self) -> Result<&mut [Screen; 2]> {
        (self.screens.as_mut()).ok_or(Error::Missing("a key frame"))
    }

    /// Reads what the pixels are, and makes both pictures black.
    fn start(&mut self, data: &mut Bytes) -> Result<()> {
        if !data.0.starts_with(&INFO.to_le_bytes()) {
            let screens = self.screens()?;
            screens.iter_mut().for_each(|screen| screen.bytes.fill(0));
            return Ok(());
        }
        data.take(8)?;
        let size = (number(data)?, number(data)?);
        data.take(30)?;
        let bits = data.small_word()?;
        data.take(24)?;
        check_size(size.0, size.1)?;
        let layout = match bits {
            24 => return Err(Error::Invalid("the number of bits per pixel")),
            _ => usual_layout(bits)?,
        };
        if bits == 8 {
            self.palette = read_palette(data.take(1024)?);
        }
        self.screens = Some([(); 2].map(|()| Screen::new(size, layout)));
        Ok(())
    }

    /// Reads both pictures.
    fn read_key(&mut self, data: &mut Bytes) -> Result<()> {
        if data.0.starts_with(&INFO.to_le_bytes()) {
            self.start(data)?;
        }
        let screens = self.screens()?;
        let (width, height) = (screens[0].stride(), screens[0].height);
        let stride = width.next_multiple_of(if screens[0].layout.1 == 1 { 4 } else { 1 });
        let bytes = inflate(data.0, 2 * stride * height)?;
        let mut bytes = Bytes(&bytes);
        for screen in screens {
            for row in screen.bytes.chunks_exact_mut(width).rev() {
                row.copy_from_slice(&bytes.take(stride)?[..width]);
            }
        }
        Ok(())
    }

    /// Copies rectangles.
    fn move_parts(&mut self, data: &mut Bytes) -> Result<()> {
        let [first, second] = self.screens()?;
        data.take(8)?;
        let count = number(data)?;
        data.take(8)?;
        let kind = number(data)?;
        if count > first.width * first.height {
            return Err(Error::Invalid("the number of rectangles"));
        }
        for part in rest(data, kind, 16 * count)?.as_chunks::<16>().0 {
            let words: [usize; 7] = std::array::from_fn(|at| {
                u16::from_le_bytes([part[2 * at], part[2 * at + 1]]).into()
            });
            let [kind, x, y, right, bottom, from_x, from_y] = words;
            let (most_x, most_y) = (first.width, first.height);
            if x >= right || y >= bottom || right >= most_x || bottom >= most_y {
                continue;
            }
            let size = (right - x, bottom - y);
            let (Ok(to), Ok(from)) = (first.rows((x, y), size), first.rows((from_x, from_y), size))
            else {
                continue;
            };
            match kind {
                0 => {
                    let old: Vec<_> = from.map(|row| first.bytes[row].to_vec()).collect();
                    (to.zip(old)).for_each(|(row, old)| first.bytes[row].copy_from_slice(&old));
                }
                1 => to.for_each(|row| first.bytes[row].fill(0)),
                2 => to.for_each(|row| {
                    second.bytes[row.clone()].copy_from_slice(&first.bytes[row]);
                }),
                _ => return Err(Error::Invalid("the kind of a rectangle")),
            }
        }
        Ok(())
    }

    /// Changes bytes in a rectangle. What was there goes to the other picture.
    fn change(&mut self, data: &mut Bytes) -> Result<()> {
        let [first, second] = self.screens()?;
        data.take(12)?;
        let size = number(data)?;
        let [x, y, width, height]: [Result<usize>; 4] = std::array::from_fn(|_| number(data));
        let rows = first.rows((x?, y?), (width?, height?))?;
        data.take(4)?;
        let kind = number(data)?;
        let places: Vec<usize> = rows.rev().flatten().collect();
        if size > 3 * places.len() && kind == 1 {
            return Err(Error::Invalid("the size of the data"));
        }
        let data = rest(data, kind, size)?;
        let (mut data, mut places) = (Bytes(&data), &places[..]);
        while !data.0.is_empty() {
            let [kind, count] = data.array()?;
            // Some kinds change groups of four bytes.
            let size = match kind {
                1..=4 => 1,
                7 | 10 | 12 | 13 => 4,
                _ => return Err(Error::Invalid("the kind of a change")),
            };
            let count = (size * usize::from(count)).min(places.len());
            let (now, later) = places.split_at(count);
            places = later;
            let repeated = match kind {
                4 | 7 => data.take(size)?,
                _ => &[],
            };
            let new = match kind {
                3 | 13 => data.take(count)?,
                _ => repeated,
            };
            match kind {
                1 | 10 => {}
                2 | 12 => now.iter().for_each(|&at| {
                    std::mem::swap(&mut first.bytes[at], &mut second.bytes[at]);
                }),
                _ => now.iter().zip(new.iter().cycle()).for_each(|(&at, &new)| {
                    second.bytes[at] = std::mem::replace(&mut first.bytes[at], new);
                }),
            }
        }
        Ok(())
    }

    fn read_cursor(&mut self, data: &mut Bytes) -> Result<()> {
        data.take(8)?;
        let size = (number(data)?, number(data)?);
        data.take(12)?;
        let bytes = number(data)?;
        let screen = &self.screens()?[0];
        if size.0 > screen.width || size.1 > screen.height || bytes != 3 * size.0 * size.1 {
            return Err(Error::Invalid("the size of the cursor"));
        }
        let colors = rest(data, 1, bytes)?;
        self.cursor = Some(Cursor { size, colors });
        Ok(())
    }

    fn read_part(&mut self, name: [u8; 4], data: &mut Bytes) -> Result<()> {
        match &name {
            b"FINT" | b"INIT" => self.start(data),
            b"KFRM" => self.read_key(data),
            b"DLTA" => self.change(data),
            b"MOVE" => self.move_parts(data),
            b"MOUS" => self.read_cursor(data),
            b"MPOS" => {
                data.take(8)?;
                self.place = (number(data)?, number(data)?);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Reads all parts of a packet. Returns whether it is a key frame.
    fn read(&mut self, mut data: Bytes) -> Result<bool> {
        let mut is_key = false;
        while !data.0.is_empty() {
            let mut name = data.array()?;
            if [b"KBND", b"BNDL"].contains(&&name) {
                is_key = &name == b"KBND";
                name = data.array()?;
            }
            let size = number(&mut data)?;
            self.read_part(name, &mut Bytes(data.take(size)?))?;
        }
        Ok(is_key)
    }

    fn draw_cursor(&self, screen: &mut Screen) {
        let Some(Cursor { size, colors }) = &self.cursor else {
            return;
        };
        let Ok(rows) = screen.rows(self.place, *size) else {
            return;
        };
        let palette = self.palette.as_deref();
        let pixel = screen.layout.1;
        for (row, colors) in rows.zip(colors.chunks_exact(3 * size.0.max(1)).rev()) {
            let pixels = screen.bytes[row].chunks_exact_mut(pixel);
            for (to, color) in pixels.zip(colors.as_chunks().0) {
                // The first color is not drawn.
                if self.is_see_through(color) {
                    continue;
                }
                let &[a, b, c] = color;
                match to {
                    [number] => {
                        let distance = |&[red, green, blue]: &[u8; 3]| {
                            let pairs = [(a, blue), (b, green), (c, red)];
                            (pairs.map(|(a, b)| u32::from(a.abs_diff(b))).iter()).sum::<u32>()
                        };
                        let colors = palette.into_iter().flatten().enumerate();
                        let best = colors.min_by_key(|(_, color)| distance(color));
                        *number = best.map_or(0, |(number, _)| number as u8);
                    }
                    [low, high] => {
                        let [a, b, c] = [a, b, c].map(|value| u16::from(value >> 3));
                        [*low, *high] = (a | b << 5 | c << 10).to_le_bytes();
                    }
                    _ => to[..3].copy_from_slice(&[c, b, a]),
                }
            }
        }
    }

    fn is_see_through(&self, color: &[u8; 3]) -> bool {
        (self.cursor.as_ref()).is_some_and(|cursor| cursor.colors.starts_with(color))
    }
}

impl Format for RemotelyAnywhere {
    /// The data has the size.
    fn configure(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        // This one says that nothing has changed.
        if data.is_empty() || data.starts_with(b"EMPT") {
            return Ok(());
        }
        let result = self.read(Bytes(data));
        let is_key = result == Ok(true);
        self.is_damaged = result.is_err() || self.is_damaged && !is_key;
        let Some([screen, _]) = &self.screens else {
            return result.and(Err(Error::Missing("a key frame")));
        };
        let mut screen = screen.clone();
        self.draw_cursor(&mut screen);
        let palette = self.palette.as_deref().unwrap_or(&[[0; 3]; 256]);
        screen.show(palette, timestamp, (is_key, self.is_damaged), output)?;
        result.map(|_| ())
    }

    fn reset(&mut self) {
        *self = RemotelyAnywhere::default();
    }
}
