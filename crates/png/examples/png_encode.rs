//! Measure encode time on a local static PNG, without file I/O or decoding.
use ml2d_png::{decode_rgba8, encode_rgba8};
use std::{hint::black_box, time::Instant};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let img = decode_rgba8(&std::fs::read(&path)?, 64 * 1024 * 1024)?;
        let encode = || encode_rgba8(black_box(img.pixels.as_flattened()), img.width, img.height);
        let png = encode()?;
        assert_eq!(decode_rgba8(&png, img.pixels.len())?.pixels, img.pixels);
        for _ in 0..6 {
            black_box(encode()?);
        }
        let mut samples = Vec::new();
        for _ in 0..31 {
            let start = Instant::now();
            let out = black_box(encode()?);
            samples.push(start.elapsed());
            assert_eq!(out.len(), png.len());
        }
        samples.sort_unstable();
        println!(
            "{path}  {}x{}  {:.3} ms median  {} bytes",
            img.width,
            img.height,
            samples[15].as_secs_f64() * 1000.0,
            png.len()
        );
    }
    Ok(())
}
