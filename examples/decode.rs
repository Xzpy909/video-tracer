//! Decodes a raw stream, such as an `.m2v` file. Writes the frames as raw
//! samples, one plane after the other, or measures the time if there is no
//! output file. Samples with more than 8 bits take two bytes each, the lower one
//! first.
//!
//! ```sh
//! cargo run --release --example decode -- [--threads 4] clip.m2v [clip.yuv]
//! ```

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use video_tracer::{Codec, Decoder, Frame, packets};

fn codec(path: &Path) -> Option<Codec> {
    Some(match path.extension()?.to_str()? {
        "m2v" | "m1v" | "mpg2" => Codec::Mpeg2,
        "m4v" => Codec::Mpeg4,
        "h263" => Codec::H263,
        "apv" => Codec::Apv,
        "prores" => Codec::ProRes,
        "vc1" => Codec::Vc1,
        "mjpeg" => Codec::MotionJpeg,
        "dnxhd" | "dnxhr" => Codec::Dnxhd,
        "dv" => Codec::Dv,
        _ => return None,
    })
}

fn write(frame: &Frame, output: &mut impl Write) -> std::io::Result<()> {
    for plane in 0..frame.plane_count() {
        for row in frame.rows(plane).into_iter().flatten() {
            output.write_all(row)?;
        }
        for row in frame.rows_16(plane).into_iter().flatten() {
            let bytes: Vec<u8> = row.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            output.write_all(&bytes)?;
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments: Vec<_> = std::env::args().skip(1).collect();
    let mut threads = 1;
    if let Some(at) = arguments.iter().position(|a| a == "--threads") {
        threads = arguments.get(at + 1).ok_or("how many threads?")?.parse()?;
        arguments.drain(at..at + 2);
    }
    let input = Path::new(arguments.first().ok_or("which file?")?);
    let codec = codec(input).ok_or("the file name does not tell the format")?;
    let mut output = match arguments.get(1) {
        Some(path) => Some(BufWriter::new(File::create(path)?)),
        None => None,
    };
    let stream = fs::read(input)?;

    let start = Instant::now();
    let mut decoder = Decoder::with_threads(codec, threads);
    let mut count = 0;
    let mut take = |decoder: &mut Decoder| -> std::io::Result<()> {
        while let Some(frame) = decoder.next_frame() {
            count += 1;
            if let Some(output) = &mut output {
                write(&frame, output)?;
            }
        }
        Ok(())
    };
    for (number, packet) in packets(codec, &stream).enumerate() {
        if let Err(error) = decoder.decode(packet, None) {
            eprintln!("packet {number}: {error}");
        }
        take(&mut decoder)?;
    }
    decoder.flush();
    take(&mut decoder)?;
    let time = start.elapsed().as_secs_f64();
    println!("{count} frames, {:.1} per second", f64::from(count) / time);
    Ok(())
}
