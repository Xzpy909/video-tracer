//! id CIN, the videos of a game. Each pixel has a Huffman code that depends on the one before.

use super::{Canvas, Palette, Pixels, read_palette};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

/// The tables have how often each color comes after each other one.
const TABLES: usize = 256 * 256;

/// The codes after one color. Nodes below 256 are colors, and the others have two nodes each. The
/// last one is the root.
struct Tree(Vec<[u16; 2]>);

impl Tree {
    fn new(counts: &[u8]) -> Tree {
        let mut left: Vec<(u32, u16)> = (0..)
            .zip(counts)
            .filter(|(_, count)| **count > 0)
            .map(|(color, &count)| (count.into(), color))
            .collect();
        let mut nodes = Vec::new();
        // The first one of those with the least count.
        let take = |left: &mut Vec<(u32, u16)>| {
            let (place, _) = left.iter().enumerate().min_by_key(|(_, node)| **node)?;
            Some(left.remove(place))
        };
        while left.len() > 1 {
            let [Some(first), Some(second)] = [take(&mut left), take(&mut left)] else {
                break;
            };
            left.push((first.0 + second.0, 256 + nodes.len() as u16));
            nodes.push([first.1, second.1]);
        }
        Tree(nodes)
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    trees: Vec<Tree>,
    palette: Option<Box<Palette>>,
}

impl Decoder {
    /// Returns the pixels, and whether any are missing.
    fn read(&self, data: &[u8], (width, height): (usize, usize)) -> (Canvas, bool) {
        let mut canvas = Canvas::new(width, height);
        let mut bits = data
            .iter()
            .flat_map(|byte| (0..8).map(move |bit| byte >> bit & 1));
        let mut last = 0;
        for pixel in &mut canvas.pixels {
            let tree = &self.trees[last].0;
            let mut node = 255 + tree.len();
            while node > 255 {
                let Some(bit) = bits.next() else {
                    return (canvas, true);
                };
                node = tree[node - 256][usize::from(bit)].into();
            }
            *pixel = node as u32;
            last = node;
        }
        (canvas, false)
    }
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    /// Takes the tables, a palette, or both.
    fn configure(&mut self, config: &[u8]) -> Result<()> {
        match config.len() {
            1024 => self.palette = read_palette(config),
            TABLES.. => {
                let (tables, rest) = config.split_at(TABLES);
                self.trees = tables.chunks(256).map(Tree::new).collect();
                if !rest.is_empty() {
                    self.palette = read_palette(rest);
                }
            }
            _ => return Err(Error::Invalid("the size of the tables")),
        }
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        let size = self.size.ok_or(Error::Missing("the size"))?;
        check_size(size.0, size.1)?;
        if data.is_empty() {
            return Ok(());
        }
        if self.trees.is_empty() {
            return Err(Error::Missing("the tables"));
        }
        let palette = self.palette.as_ref().ok_or(Error::Missing("the palette"))?;
        let (canvas, is_damaged) = self.read(data, size);
        let flags = (!is_damaged, is_damaged);
        canvas.show(size, Pixels::Numbers, palette, timestamp, flags, output)?;
        match is_damaged {
            true => Err(Error::UnexpectedEnd),
            false => Ok(()),
        }
    }

    fn reset(&mut self) {}
}
