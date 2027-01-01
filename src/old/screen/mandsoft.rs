//! Mandsoft and Screen Recorder Gold. They have runs as in Microsoft RLE, packed with zlib, but
//! the runs can go on in the next row.

use super::*;
use crate::inflate::inflate;

fn draw(data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
    let most = 2 * (screen.stride().next_multiple_of(4) * screen.height);
    let data = inflate(data, most)?;
    let mut data = Bytes(&data);
    let pixel = screen.layout.1;
    let (mut x, mut y, mut drawn) = (0, 0, 0);
    loop {
        let start = y * screen.width + x;
        let count = match (data.byte()?, data.0.first()) {
            (0, Some(0)) => {
                data.byte()?;
                (x, y) = (0, y + 1);
                continue;
            }
            (0, Some(1)) => break,
            (0, Some(2)) => {
                let [_, right, up] = data.array()?;
                (x, y) = (x + usize::from(right), y + usize::from(up));
                continue;
            }
            (0, _) => {
                let count = usize::from(data.byte()?);
                for part in screen.parts(start, count)? {
                    let bytes = data.take(part.len())?;
                    screen.bytes[part].copy_from_slice(bytes);
                }
                if pixel == 1 && count % 2 == 1 {
                    data.byte()?;
                }
                count
            }
            (count, _) => {
                let count = count.into();
                screen.fill(start, count, data.take(pixel)?)?;
                count
            }
        };
        x += count;
        drawn += count;
    }
    Ok(drawn == screen.width * screen.height)
}

#[derive(Default)]
pub(crate) struct Mandsoft;

impl Record for Mandsoft {
    fn has_picture(&self, data: &[u8]) -> bool {
        data.len() > 2
    }

    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        layout_with_alpha(bits)
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        // The first byte is hidden behind another one.
        let mut packed = data[2..].to_vec();
        packed[0] ^= data[0];
        draw(&packed, screen)
    }
}

#[derive(Default)]
pub(crate) struct Gold;

impl Record for Gold {
    fn has_picture(&self, data: &[u8]) -> bool {
        data.len() > 2
    }

    fn layout(&self, bits: u16, _: &[u8]) -> Result<Layout> {
        layout_with_alpha(bits)
    }

    fn change(&mut self, data: &[u8], screen: &mut Screen) -> Result<IsWhole> {
        draw(data, screen)
    }
}
