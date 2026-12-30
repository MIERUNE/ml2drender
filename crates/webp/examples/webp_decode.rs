//! Compare RGBA8 decode time on local WebP tiles.
use std::{hint::black_box, io::Cursor, time::Instant};

fn baseline(bytes: &[u8]) -> Vec<u8> {
    let mut reader = image_webp::WebPDecoder::new(Cursor::new(bytes)).unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    reader.read_image(&mut data).unwrap();
    if reader.has_alpha() {
        data
    } else {
        data.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
    }
}

fn decode(bytes: &[u8]) -> Vec<u8> {
    ml2d_webp::decode_rgba8(bytes).expect("expected a supported VP8L tile").pixels.into_flattened()
}

fn main() -> std::io::Result<()> {
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path)?;
        assert!(baseline(&bytes) == decode(&bytes), "RGBA mismatch in {path}");
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..52 {
            for i in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                let input = black_box(bytes.as_slice());
                let pixels = black_box(if i == 0 { baseline(input) } else { decode(input) });
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                drop(pixels);
                if round >= 4 {
                    samples[i].push(elapsed);
                }
            }
        }
        for (i, decoder) in ["image-webp", "ml2d-webp"].into_iter().enumerate() {
            samples[i].sort_unstable_by(f64::total_cmp);
            let median = (samples[i][23] + samples[i][24]) * 0.5;
            println!("{path}  {decoder}  {median:.3} ms");
        }
    }
    Ok(())
}
