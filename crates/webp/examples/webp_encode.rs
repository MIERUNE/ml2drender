//! Compare the renderer's former image-webp settings and ml2d-webp on raw RGBA8.
use std::{hint::black_box, time::Instant};

fn baseline(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut bytes);
    let mut params = image_webp::EncoderParams::default();
    params.use_predictor_transform = false;
    encoder.set_params(params);
    encoder.encode(rgba, w, h, image_webp::ColorType::Rgba8).unwrap();
    bytes
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "expected WIDTH HEIGHT FILE.raw ...";
    let w = args.next().ok_or(usage)?.parse()?;
    let h = args.next().ok_or(usage)?.parse()?;
    if args.len() == 0 {
        return Err(usage.into());
    }
    for path in args {
        let rgba = std::fs::read(&path)?;
        ml2d_webp::encode_rgba8(&rgba, w, h)?;
        let mut samples = [Vec::new(), Vec::new()];
        let mut sizes = [0; 2];
        for round in 0..20 {
            for i in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                let input = black_box(rgba.as_slice());
                let bytes =
                    black_box(if i == 0 { baseline(input, w, h) } else { ml2d_webp::encode_rgba8(input, w, h)? });
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                sizes[i] = bytes.len();
                if round >= 4 {
                    samples[i].push(elapsed);
                }
            }
        }
        for (i, encoder) in ["image-webp", "ml2d-webp"].into_iter().enumerate() {
            samples[i].sort_unstable_by(f64::total_cmp);
            let median = (samples[i][7] + samples[i][8]) * 0.5;
            println!("{path}  {encoder}  {median:.3} ms  {} bytes", sizes[i]);
        }
    }
    Ok(())
}
