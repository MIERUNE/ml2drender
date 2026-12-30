//! Measure complete PNG-to-RGBA8 decoding on local files, excluding file I/O.
use ml2d_png::decode_rgba8;
use std::{hint::black_box, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path)?;
        let decode = || decode_rgba8(black_box(&bytes), 64 * 1024 * 1024);
        let image = decode()?;
        for _ in 0..6 {
            black_box(decode()?);
        }
        let mut samples = Vec::with_capacity(31);
        for _ in 0..31 {
            let start = Instant::now();
            let out = black_box(decode()?);
            samples.push(start.elapsed());
            assert_eq!(out.pixels.len(), image.pixels.len());
        }
        samples.sort_unstable();
        println!("{path}  {}x{}  {:.3} ms median", image.width, image.height, samples[15].as_secs_f64() * 1000.0);
    }
    Ok(())
}
