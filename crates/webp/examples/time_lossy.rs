//! Time both sides of VP8 on repeatable, opaque 512x512 images.
use ml2d_webp::{decode_rgba8, encode_lossy_rgba8};
use std::{hint::black_box, time::Instant};

const SIDE: u32 = 512;

fn median<T>(mut run: impl FnMut() -> T) -> f64 {
    for _ in 0..3 {
        black_box(run());
    }
    let mut times = [0.0; 15];
    for time in &mut times {
        let start = Instant::now();
        black_box(run());
        *time = start.elapsed().as_secs_f64() * 1000.0;
    }
    times.sort_unstable_by(f64::total_cmp);
    times[times.len() / 2]
}

fn measure(name: &str, mut pixel: impl FnMut(u32, u32) -> [u8; 3]) {
    let rgba: Vec<_> = (0..SIDE * SIDE)
        .map(|i| {
            let [r, g, b] = pixel(i % SIDE, i / SIDE);
            [r, g, b, 255]
        })
        .collect();
    let encode = || encode_lossy_rgba8(black_box(rgba.as_flattened()), SIDE, SIDE, 80).unwrap();
    let file = encode();
    let enc = median(encode);
    let dec = median(|| decode_rgba8(black_box(&file)).unwrap());
    println!("{name:10} encode {enc:.3} ms  decode {dec:.3} ms  {} bytes", file.len());
}

fn main() {
    measure("lines", |x, y| {
        if (x + 2 * y) % 107 < 3 || (3 * x + y) % 197 < 6 {
            [239, 170, 83]
        } else if (x / 74 + y / 102).is_multiple_of(5) {
            [88, 167, 201]
        } else {
            [238, 231, 218]
        }
    });
    measure("gradient", |x, y| [(3 * x + y / 16) as u8, (y / 2 + x / 17) as u8, ((x ^ y) / 2) as u8]);
    let mut seed = 37u32;
    measure("noise", |_, _| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let [r, g, b, _] = seed.to_le_bytes();
        [r, g, b]
    });
    measure("solid", |_, _| [0; 3]);
}
