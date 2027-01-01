//! The videos of VMware, which are what its remote desktop (VNC) sends. The cursor comes on its
//! own, and the rows start at the top.

use super::*;

/// The picture of the cursor.
#[derive(Default)]
struct Cursor {
    size: (usize, usize),
    /// The point that is at the place of the cursor.
    point: (usize, usize),
    /// The bits of the screen that stay, and after all of them those that change then.
    masks: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct VMware {
    is_big_endian: bool,
    cursor: Cursor,
    /// Where the cursor is, less the point in its picture.
    place: (isize, isize),
}

/// Takes the bytes of some pixels, and puts the least significant one of each first.
fn take_pixels(
    data: &mut Bytes,
    count: usize,
    pixel: usize,
    is_big_endian: bool,
) -> Result<Vec<u8>> {
    let mut pixels = data.take(count * pixel)?.to_vec();
    if is_big_endian {
        pixels.chunks_exact_mut(pixel).for_each(<[u8]>::reverse);
    }
    Ok(pixels)
}

impl VMware {
    /// Draws blocks of 16x16 pixels, which have a background and rectangles in front of it.
    fn draw_blocks(
        &self,
        data: &mut Bytes,
        screen: &mut Screen,
        (left, top): (usize, usize),
        (width, height): (usize, usize),
    ) -> Result<()> {
        let pixel = screen.layout.1;
        let (mut back, mut front) = (vec![0; pixel], vec![0; pixel]);
        for (y, x) in (0..height)
            .step_by(16)
            .flat_map(|y| (0..width).step_by(16).map(move |x| (y, x)))
        {
            let size = (16.min(width - x), 16.min(height - y));
            let flags = data.byte()?;
            let color = |data: &mut Bytes| take_pixels(data, 1, pixel, self.is_big_endian);
            let rows = screen.rows((left + x, top + y), size)?;
            if flags & 1 != 0 {
                let pixels = take_pixels(data, size.0 * size.1, pixel, self.is_big_endian)?;
                for (row, pixels) in rows.zip(pixels.chunks_exact(size.0 * pixel)) {
                    screen.bytes[row].copy_from_slice(pixels);
                }
                continue;
            }
            if flags & 2 != 0 {
                back = color(data)?;
            }
            if flags & 4 != 0 {
                front = color(data)?;
            }
            let count = if flags & 8 != 0 { data.byte()? } else { 0 };
            fill(screen, rows, &back);
            for _ in 0..count {
                if flags & 16 != 0 {
                    front = color(data)?;
                }
                let [place, size] = data.array()?;
                let halves = |byte: u8| (usize::from(byte >> 4), usize::from(byte & 15));
                let ((across, down), (wide, high)) = (halves(place), halves(size));
                if x + across + wide >= width || y + down + high >= height {
                    return Err(Error::Invalid("the place of a rectangle"));
                }
                let place = (left + x + across, top + y + down);
                let rows = screen.rows(place, (wide + 1, high + 1))?;
                fill(screen, rows, &front);
            }
        }
        Ok(())
    }
}

fn fill(screen: &mut Screen, rows: impl Iterator<Item = Range<usize>>, color: &[u8]) {
    for row in rows {
        let pixels = screen.bytes[row].chunks_exact_mut(color.len());
        pixels.for_each(|pixel| pixel.copy_from_slice(color));
    }
}

impl Record for VMware {
    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        match bits {
            // There are always four bytes.
            24 => usual_layout(32),
            _ => usual_layout(bits),
        }
    }

    fn reset(&mut self) {
        *self = VMware::default();
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        let pixel = screen.layout.1;
        let mut data = Bytes(data);
        data.take(2)?;
        let mut is_whole = false;
        for _ in 0..data.word()? {
            let [x, y, width, height]: [Result<usize>; 4] =
                std::array::from_fn(|_| data.word().map(usize::from));
            let (place, size) = ((x?, y?), (width?, height?));
            let kind = data.array::<4>()?;
            let area = size.0 * size.1;
            match &kind {
                [0, 0, 0, 0] => {
                    let pixels = take_pixels(&mut data, area, pixel, self.is_big_endian)?;
                    let rows = screen.rows(place, size)?;
                    for (row, pixels) in rows.zip(pixels.chunks_exact((size.0 * pixel).max(1))) {
                        screen.bytes[row].copy_from_slice(pixels);
                    }
                }
                [0, 0, 0, 5] => self.draw_blocks(&mut data, screen, place, size)?,
                b"WMVd" => {
                    data.take(2)?;
                    let point = match place.0 <= size.0 && place.1 <= size.1 {
                        true => place,
                        false => (0, 0),
                    };
                    self.cursor = Cursor {
                        size,
                        point,
                        masks: take_pixels(&mut data, 2 * area, pixel, self.is_big_endian)?,
                    };
                }
                b"WMVf" => {
                    let point = self.cursor.point;
                    self.place = (
                        place.0 as isize - point.0 as isize,
                        place.1 as isize - point.1 as isize,
                    );
                }
                b"WMVi" => {
                    let [_, _, order] = data.array()?;
                    if order > 1 {
                        return Err(Error::Invalid("the order of the bytes"));
                    }
                    self.is_big_endian = order == 1;
                    data.take(13)?;
                }
                b"WMVe" | b"WMVj" => drop(data.take(2)?),
                b"WMVg" => drop(data.take(10)?),
                b"WMVh" => drop(data.take(4)?),
                _ => return Err(Error::Unsupported("this kind of rectangle")),
            }
            is_whole |= kind[..3] == [0; 3] && size == (screen.width, screen.height);
        }
        Ok(is_whole)
    }

    fn finish(&self, screen: &mut Screen) {
        let pixel = screen.layout.1;
        let (width, height) = self.cursor.size;
        let (stays, changes) = self.cursor.masks.split_at(width * height * pixel);
        for (at, (stays, changes)) in (stays.chunks_exact(pixel))
            .zip(changes.chunks_exact(pixel))
            .enumerate()
        {
            let x = self.place.0.checked_add_unsigned(at % width);
            let y = self.place.1.checked_add_unsigned(at / width);
            let [Some(x), Some(y)] = [x, y].map(|at| at.and_then(|at| usize::try_from(at).ok()))
            else {
                continue;
            };
            if x >= screen.width || y >= screen.height {
                continue;
            }
            let start = (y * screen.width + x) * pixel;
            let bytes = screen.bytes[start..].iter_mut();
            for (byte, (stays, changes)) in bytes.zip(stays.iter().zip(changes)) {
                *byte = *byte & stays ^ changes;
            }
        }
    }
}
