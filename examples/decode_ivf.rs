// SPDX-License-Identifier: BSD-2-Clause
//! Decode AV1 in IVF on one thread to raw planar YUV on standard output.
//! `cargo run --release --example decode_ivf -- input.ivf > output.yuv`
//! Omit the file name to read stdin. High-bit-depth output uses native-endian u16.

use std::env;
use std::error::Error;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};

use rav1d::PlanarImageComponent::{U, V, Y};
use rav1d::{Decoder, Picture, Settings};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn decode(mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut header = [0; 32];
    input.read_exact(&mut header)?;
    if &header[..12] != b"DKIF\0\0\x20\0AV01" {
        return Err("expected AV1 in IVF with a 32-byte version 0 header".into());
    }
    // Bound allocations from untrusted headers in this example.
    let mut settings = Settings::single_threaded();
    settings.set_frame_size_limit(8192 * 8192);
    let mut decoder = Decoder::with_settings(&settings)?;
    let mut write_picture = |picture: Picture| -> Result<()> {
        for component in [Y, U, V] {
            for row in picture.plane_rows(component) {
                output.write_all(row)?;
            }
        }
        Ok(())
    };
    while !input.fill_buf()?.is_empty() {
        let mut size = [0; 4];
        let mut timestamp = [0; 8];
        input.read_exact(&mut size)?;
        input.read_exact(&mut timestamp)?;
        let size = u32::from_le_bytes(size) as usize;
        if !(1..=64 * 1024 * 1024).contains(&size) {
            return Err("expected a nonempty IVF packet of at most 64 MiB".into());
        }
        let mut packet = vec![0; size].into_boxed_slice();
        input.read_exact(&mut packet)?;
        decoder.decode_packet(
            packet,
            Some(i64::from_le_bytes(timestamp)),
            &mut write_picture,
        )?;
    }
    decoder.finish(write_picture)?;
    output.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let input: Box<dyn Read> = match env::args_os().nth(1) {
        Some(path) => Box::new(File::open(path)?),
        None => Box::new(io::stdin().lock()),
    };
    decode(BufReader::new(input), BufWriter::new(io::stdout().lock()))
}
