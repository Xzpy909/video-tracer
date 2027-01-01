//! MSS1. All pixels are numbers of colors in a palette.

use super::super::{Canvas, Pixels};
use super::coder::{Coder, Coder1};
use super::{Models, Rectangle, Screen, Setup};
use crate::decoder::Format;
use crate::error::{Error, Result};
use crate::output::Output;
use crate::picture::check_size;

#[derive(Default)]
pub(crate) struct Decoder {
    size: Option<(usize, usize)>,
    config: Option<Vec<u8>>,
    video: Option<Video>,
}

struct Video {
    free: usize,
    screen: Screen,
    models: Models,
    /// Whether there was a key frame, and all after it was fine.
    is_ready: bool,
}

impl Format for Decoder {
    fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
        self.video = None;
    }

    fn configure(&mut self, config: &[u8]) -> Result<()> {
        Setup::new(config, self.size, false)?;
        self.config = Some(config.to_vec());
        self.video = None;
        Ok(())
    }

    fn decode(&mut self, data: &[u8], timestamp: Option<i64>, output: &mut Output) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let config = self.config.as_ref();
        let config = config.ok_or(Error::Missing("the configuration"))?;
        let video = match &mut self.video {
            Some(video) => video,
            video => {
                let setup = Setup::new(config, self.size, false)?;
                check_size(setup.size.0, setup.size.1)?;
                video.insert(Video {
                    free: setup.free,
                    screen: Screen::new(setup.size, setup.palette, false),
                    models: Models::new(setup.colors, false),
                    is_ready: false,
                })
            }
        };
        let Video {
            free,
            screen,
            models,
            is_ready,
        } = video;
        let coder = &mut Coder1::new(data);
        let is_key = !coder.bit();
        if is_key {
            models.reset();
            if *free > 0 {
                let count = coder.number(*free + 1);
                for color in &mut screen.palette[256 - *free..][..count] {
                    let [red, green, blue] = [(); 3].map(|()| coder.number(256) as u8);
                    *color = u32::from_be_bytes([0, red, green, blue]);
                }
            }
        } else if !*is_ready {
            return Err(Error::Missing("a key frame"));
        }
        let (width, height) = screen.size;
        let all = Rectangle {
            x: 0,
            y: 0,
            width,
            height,
        };
        let result = screen.read(coder, models, all, is_key);
        *is_ready = result.is_ok();
        let mut canvas = Canvas::new(width, height);
        for (numbers, y) in screen.numbers.chunks_exact(width).zip((0..height).rev()) {
            for (pixel, &number) in canvas.row(y).iter_mut().zip(numbers) {
                *pixel = screen.palette[usize::from(number)];
            }
        }
        let (kind, flags) = (Pixels::Rgb, (is_key, result.is_err()));
        canvas.show(
            (width, height),
            kind,
            &[[0; 3]; 256],
            timestamp,
            flags,
            output,
        )?;
        result
    }

    fn reset(&mut self) {
        self.video = None;
    }
}
